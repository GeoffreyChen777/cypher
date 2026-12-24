// Memory tools (docs/design/memory.md §3, §5). The engine embeds this file,
// writes it beside engine-client.mjs and loads it with `-e` into every Pi it
// starts; the tools register only when the engine gave the run memory
// (CYPHER_MEMORY) and the run belongs to a chat. Every tool is a thin call to
// the engine's `MemoryTool` RPC: the engine resolves which stores the chat
// sees, enforces read-only roots, holds writes from runs that read untrusted
// content and formats the answer, so nothing here decides what is visible.
//
// The tools follow the shared tool module's shape (pi-runtime/tools/tool.ts,
// docs/design/runtimes.md §6.1): each descriptor carries its handler and
// `readOnly`, and `registerPi` below is the Pi adapter. This file ships with
// the desktop app, not the Runtime, so it keeps its own copy of the few lines
// it needs instead of importing the Runtime's module: neither depends on the
// other's version.
import { pathToFileURL } from "node:url";
import { Type } from "typebox";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

const CALL_TIMEOUT_MS = 30_000;
const SESSION_CONTEXT_SYMBOL = Symbol.for("cypher.pi.sessionContext.v1");

type SessionContextView = {
  chatId?: string;
  memoryEnabled?: boolean;
  engineSocket?: string;
  engineClientModule?: string;
  lockedTools?: readonly string[];
  onClose?: (fn: () => void | Promise<void>) => void;
};

function currentSessionCtx(): SessionContextView | undefined {
  const storage = (globalThis as Record<symbol, { getStore?: () => SessionContextView | undefined } | undefined>)[
    SESSION_CONTEXT_SYMBOL
  ];
  return storage?.getStore?.();
}

type EngineClient = {
  call(method: string, params?: unknown, options?: { timeoutMs?: number }): Promise<any>;
  close?(): void;
};

/** The engine's answer; `isError` when it refused the call or the call failed (rpc/memory.rs, as `BotTool`'s). */
type Answer = { text: string; isError: boolean };

function createMemoryCaller(sessionCtx?: SessionContextView) {
  let connecting: Promise<EngineClient> | undefined;
  const reset = () => {
    const pending = connecting;
    connecting = undefined;
    void pending?.then((client) => client.close?.(), () => {});
  };
  sessionCtx?.onClose?.(reset);
  const engine = (): Promise<EngineClient> => {
    connecting ??= (async () => {
      const ctx = sessionCtx ?? currentSessionCtx();
      const module = ctx ? ctx.engineClientModule : process.env.CYPHER_ENGINE_CLIENT_MODULE;
      if (!module) throw new Error("the Cypher engine is not reachable from this run");
      const { connectEngine } = await import(pathToFileURL(module).href);
      const socketPath = ctx ? ctx.engineSocket : process.env.CYPHER_ENGINE_SOCKET;
      return connectEngine(socketPath ? { socketPath } : {}) as Promise<EngineClient>;
    })().catch((error) => {
      connecting = undefined;
      throw error;
    });
    return connecting;
  };
  return async function callMemoryTool(tool: string, args: unknown, toolCallId?: string): Promise<Answer> {
    const ctx = sessionCtx ?? currentSessionCtx();
    const chatId = ctx ? ctx.chatId : process.env.CYPHER_CHAT_ID;
    const client = await engine();
    try {
      const reply = await client.call(
        "MemoryTool",
        { chatId, tool, args, toolCallId },
        { timeoutMs: CALL_TIMEOUT_MS },
      );
      return { text: typeof reply?.text === "string" ? reply.text : JSON.stringify(reply), isError: reply?.isError === true };
    } catch (error) {
      // A dropped socket is redialed on the next call.
      if (error instanceof Error && error.message.startsWith("Engine IPC")) connecting = undefined;
      throw error;
    }
  };
}

const standaloneMemoryTool = createMemoryCaller();

function text(value: string) {
  return { content: [{ type: "text" as const, text: value }], details: undefined };
}

/**
 * A call the engine refused (its words, as they are) or that failed (the tool's label and "failed:"): an error
 * result (`isError`), so every runtime records a failed call, as the workspace tools do (bot-tools.ts `failure`).
 */
function failure(value: string) {
  return { ...text(value), isError: true as const };
}

/** A tool's result, as Pi and MCP both read it (pi-runtime/tools/tool.ts `ToolResult`). */
type ToolResult = { content: { type: "text"; text: string }[]; details?: unknown; isError?: boolean };

/** One call (pi-runtime/tools/tool.ts `ToolCall`); the engine knows the chat from CYPHER_CHAT_ID. */
type ToolCall = { signal?: AbortSignal; progress?: (update: ToolResult) => void; toolUseId: string; chat?: unknown };

/** A memory tool in the shared module's shape (pi-runtime/tools/tool.ts `CypherTool`). */
export type MemoryTool = {
  name: string;
  label: string;
  description: string;
  parameters: unknown;
  /** Only reads, so it may run beside other calls (the SDK adapter's `readOnlyHint`, §6.1). */
  readOnly?: boolean;
  handler(args: unknown, call: ToolCall): Promise<ToolResult>;
};

const TOOLS = [
  {
    name: "memory",
    label: "Memory",
    description:
      "Your persistent memory: markdown files that carry what you learn across sessions. Each store you can see is a folder (/you, /project, /workspace, /role; /projects/<name> is read-only), and each store's /MEMORY.md is already in your instructions. Commands: view (a file, or a folder's listing), create (a new file, or replace one), str_replace (replace text that occurs once), insert (add text after a line; 0 = the top), delete, rename, search (rank files and lines by your words). Paths look like /project/MEMORY.md or /project/testing.md.",
    parameters: Type.Object({
      command: Type.Union(
        [
          Type.Literal("view"),
          Type.Literal("create"),
          Type.Literal("str_replace"),
          Type.Literal("insert"),
          Type.Literal("delete"),
          Type.Literal("rename"),
          Type.Literal("search"),
        ],
        { description: "What to do" },
      ),
      path: Type.Optional(Type.String({ description: "The file or folder, e.g. /project/MEMORY.md; / lists every store" })),
      file_text: Type.Optional(Type.String({ description: "create: the whole file" })),
      old_str: Type.Optional(Type.String({ description: "str_replace: text that occurs exactly once" })),
      new_str: Type.Optional(Type.String({ description: "str_replace: its replacement (may be empty)" })),
      insert_line: Type.Optional(Type.Integer({ minimum: 0, description: "insert: the line to insert after (0 = top)" })),
      insert_text: Type.Optional(Type.String({ description: "insert: the text to add" })),
      old_path: Type.Optional(Type.String({ description: "rename: the file now" })),
      new_path: Type.Optional(Type.String({ description: "rename: its new path, in the same store" })),
      view_range: Type.Optional(
        Type.Array(Type.Integer(), { minItems: 2, maxItems: 2, description: "view: [first, last] line, 1-based; -1 = the end" }),
      ),
      query: Type.Optional(Type.String({ description: "search: the words to look for" })),
    }),
  },
  {
    name: "search_history",
    label: "Search history",
    description:
      "Search past conversations you may read (this project's sessions; for a workspace, its own chat and threads and the sessions it can see) for words or phrases. Returns sessions with excerpts and message indexes for read_history.",
    parameters: Type.Object({
      query: Type.String({ description: "Words to find (all must match one message)" }),
      limit: Type.Optional(Type.Integer({ minimum: 1, maximum: 30, description: "Sessions to return (default 10)" })),
    }),
  },
  {
    name: "read_history",
    label: "Read history",
    description:
      "Read messages of one past conversation from search_history. Without `from` it returns the latest messages; pass `from` (a message index) to page.",
    parameters: Type.Object({
      session_id: Type.String({ description: "Session id from search_history" }),
      from: Type.Optional(Type.Integer({ minimum: 0, description: "First message index to read" })),
      limit: Type.Optional(Type.Integer({ minimum: 1, maximum: 60, description: "Default 20" })),
    }),
  },
];

/** Searching and reading history only read: they may run beside other calls. */
const READ_ONLY = new Set(["search_history", "read_history"]);

function buildMemoryDescriptors(callMemoryTool: ReturnType<typeof createMemoryCaller>): MemoryTool[] {
  return TOOLS.map((tool) => ({
    ...tool,
    ...(READ_ONLY.has(tool.name) ? { readOnly: true } : {}),
    async handler(args: unknown, { toolUseId }: ToolCall): Promise<ToolResult> {
      try {
        const answer = await callMemoryTool(tool.name, args ?? {}, toolUseId);
        return answer.isError ? failure(answer.text) : text(answer.text);
      } catch (error) {
        return failure(`${tool.label} failed: ${error instanceof Error ? error.message : String(error)}`);
      }
    },
  }));
}

/** Every memory tool with its handler: one `MemoryTool` call to the engine. */
export const MEMORY_TOOL_DESCRIPTORS: MemoryTool[] = buildMemoryDescriptors(standaloneMemoryTool);

/** The Pi adapter (as pi-runtime/tools/pi.ts): the descriptor's model-facing fields, and `execute` calling its handler. */
function registerPi(pi: ExtensionAPI, tools: readonly MemoryTool[]): void {
  for (const { handler, readOnly: _readOnly, ...definition } of tools) {
    pi.registerTool({
      ...definition,
      execute: (id: string, params: unknown, signal?: AbortSignal, onUpdate?: (update: ToolResult) => void) =>
        handler(params, { signal, progress: onUpdate, toolUseId: id }),
    } as any);
  }
}

export default function cypherMemory(pi: ExtensionAPI): void {
  const sessionCtx = currentSessionCtx();
  const enabled = sessionCtx
    ? sessionCtx.memoryEnabled === true && Boolean(sessionCtx.chatId)
    : Boolean(process.env.CYPHER_MEMORY && process.env.CYPHER_CHAT_ID);
  if (!enabled) return;
  const descriptors = sessionCtx ? buildMemoryDescriptors(createMemoryCaller(sessionCtx)) : MEMORY_TOOL_DESCRIPTORS;
  const offered = sessionCtx?.lockedTools
    ? descriptors.filter((tool) => sessionCtx.lockedTools!.includes(tool.name))
    : descriptors;
  registerPi(pi, offered);
}
