/**
 * Scripts (`codemode`) as a Cypher tool, for the runtimes that have no codemode of their own
 * (docs/design/commands.md §1.2, step 5): the model writes JavaScript that calls the chat's other
 * Cypher tools, run in `@earendil-works/pi-codemode`'s QuickJS sandbox (its README: "no pi
 * dependencies"). Pi chats keep Pi's built-in codemode tool (`@earendil-works/pi-coding-agent`
 * `dist/extensions/codemode/`), which this one follows: its name, description, schema, script
 * globals and result format are Pi's (tool.js, execute.js of Pi 1.5.2), so a script and its
 * result read the same on both runtimes. Offered on `runtimes: ["claude"]`.
 *
 * - Every nested call goes through the same permission decision a direct call of that tool gets
 *   (`CodemodeHost.check`: on the Claude driver, the PreToolUse decision for its
 *   `mcp__cypher__<name>`), then through the tool's own handler, which decides at execution as
 *   it does for a direct call (tools/checked-tools.ts `guarded`). An owner question a nested
 *   call raises is asked under the script's call.
 * - Scripts reach the chat's Cypher tools only: `model-only` tools (`ask_user`) and the tool
 *   itself are left out, as on Pi; the runtime's own built-ins (Claude Code's Read, Glob,
 *   WebSearch) and the owner's MCP servers run inside Claude Code, out of a script's reach.
 * - `store()`/`load()` keep their values in the chat's entries (`codemode-store`, Pi's entry).
 * - `/scripts` (`cypher-codemode.state`, the entry Pi's extensions/cypher-codemode.ts keeps) turns
 *   the tool off for the chat: a call is refused while it is off.
 *
 * The sandbox library is passed in (`CodemodeApi`): it lives in the Runtime bundle's npm tree,
 * which the driver's entry point resolves; the unit tests pass a fake.
 */
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import type { CypherTool, ToolResult } from "./tool.ts";

export const CODEMODE_TOOL = "codemode";
/** The chat's `/scripts` switch (the entry Pi's cypher-codemode.ts appends; the engine reads it too). */
export const SCRIPTS_STATE_ENTRY = "cypher-codemode.state";
const SCRIPTS_STATE_VERSION = 1;
/** One script's `store()` writes (Pi's `CODEMODE_STORE_ENTRY_TYPE`). */
export const CODEMODE_STORE_ENTRY = "codemode-store";

type Entry = { type?: unknown; customType?: unknown; data?: unknown };

/** The last `/scripts` toggle on the chat's entries, if any. */
export function scriptsState(entries: readonly unknown[]): boolean | undefined {
  for (let index = entries.length - 1; index >= 0; index--) {
    const entry = entries[index] as Entry | undefined;
    if (entry?.type !== "custom" || entry.customType !== SCRIPTS_STATE_ENTRY) continue;
    const data = entry.data as { version?: unknown; enabled?: unknown } | undefined;
    if (data?.version === SCRIPTS_STATE_VERSION && typeof data.enabled === "boolean") return data.enabled;
  }
  return undefined;
}

/** A `/scripts` toggle's entry data. */
export function scriptsStateData(enabled: boolean): { version: number; enabled: boolean } {
  return { version: SCRIPTS_STATE_VERSION, enabled };
}

/** What the tool needs from `@earendil-works/pi-codemode`. */
export interface CodemodeApi {
  CodemodeSandbox: new (options: Record<string, unknown>) => { execute(code: string, options?: Record<string, unknown>): Promise<any>; close(): Promise<void> | void };
  parseCodemodeSource(input: string): { code: string; options: { maxOutputTokens?: number; timeoutMs?: number } };
  renderToolSample(tool: { name: string; description?: string; inputSchema?: unknown; outputSchema?: unknown }): string;
  toCodemodeIdentifier(name: string): string;
}

/** What the tool needs from the chat it runs in. */
export interface CodemodeHost {
  /** The tools a script may call (the chat's Cypher tools, without `model-only` ones or this one). */
  callable(): readonly CypherTool<any, any>[];
  /** Whether scripts are on for the chat now. */
  enabled(): boolean;
  /** A direct call's permission decision for `name` before its handler: undefined = go on, else why it is refused. */
  check(name: string, args: unknown, call: { signal: AbortSignal | undefined; toolUseId: string }): Promise<string | undefined>;
  /** The chat's entries (the store's `codemode-store` writes). */
  entries(): readonly unknown[];
  appendEntry(type: string, data: unknown): void;
}

// --- Pi's model-facing text (tool.js) -------------------------------------------------------

const DESCRIPTION_INTRO = `Run JavaScript that calls other tools. The input is raw JavaScript (not JSON, no code fence), run as an async function body in a QuickJS sandbox: top-level \`await\` and \`return\` work. No Node, file system, network, or timers.
- \`await tools.<name>({ ...args })\` resolves to a string, or an object if the tool's declaration says so, and rejects with an Error on failure. A tool whose declaration returns an object resolves on failure too when it returned that object; check its fields. Calls still running when the script ends are cancelled.
- Optional first line: \`// @options: {"max_output_tokens": 10000, "timeout_ms": 60000}\``;

const GLOBALS = [
  "Globals:",
  "- `text(value)`, `image(dataUrlOrImageBlock)`, `console.log(...)`, and top-level `return` add output; `exit()` ends the script. With several text items, each starts with a `==> text N/M <==` line, and `console` lines follow the other output in one `<console_output>` block.",
  "- `store(key, value)` and `load(key)` keep JSON values across codemode calls.",
  "- `ALL_TOOLS` and `await describeTool(name)`: the nested tools below, by name.",
].join("\n");

const PROMPT_SNIPPET = "Run JavaScript that calls other tools";
const PROMPT_GUIDELINES = [
  "Use codemode to batch independent tool calls (Promise.allSettled), chain them, or filter large output, instead of many separate calls.",
];

const TEXT_OUTPUT_SCHEMA = { type: "string" };
const SCHEMA = {
  type: "object",
  properties: { code: { type: "string", description: "Raw JavaScript source." } },
  required: ["code"],
};

/** What a script sees of a tool (tool.js `toCodemodeDeclaration`). */
function declaration(tool: CypherTool<any, any>) {
  const bullets = (tool.promptGuidelines ?? []).flatMap((guideline) => (guideline.trim() ? [`- ${guideline.trim()}`] : []));
  return {
    name: tool.name,
    description: bullets.length ? `${tool.description.trim()}\n\n${bullets.join("\n")}` : tool.description,
    inputSchema: tool.parameters,
    outputSchema: outputSchemaOf(tool) ?? TEXT_OUTPUT_SCHEMA,
  };
}

/** A tool's declared output (Pi's `outputSchema`, carried in the descriptor's Pi fields). */
function outputSchemaOf(tool: CypherTool<any, any>): object | undefined {
  const schema = (tool.pi as { outputSchema?: unknown } | undefined)?.outputSchema;
  return schema && typeof schema === "object" ? schema : undefined;
}

/** The tool's description: the intro, the globals, one section per nested tool (tool.js `createCodemodeDescription`, every tool listed). */
export function codemodeDescription(api: CodemodeApi, tools: readonly CypherTool<any, any>[]): string {
  const sections = [DESCRIPTION_INTRO, GLOBALS];
  if (!tools.length) return sections.join("\n\n");
  const nested = ["Nested tools:"];
  for (const tool of tools) {
    const decl = declaration(tool);
    const id = api.toCodemodeIdentifier(decl.name);
    const heading = id === decl.name ? `### \`${id}\`` : `### \`${id}\` (\`${decl.name}\`)`;
    nested.push(`${heading}\n${api.renderToolSample(decl).trim()}`);
  }
  sections.push(nested.join("\n\n"));
  return sections.join("\n\n");
}

// --- Pi's result format (execute.js) --------------------------------------------------------

const CODEMODE_MEMORY_LIMIT_BYTES = 256 * 1024 * 1024;
const DEFAULT_MAX_OUTPUT_TOKENS = 10_000;
const CHARS_PER_TOKEN = 4;

type OutputItem = { type: "text"; text: string; console?: boolean } | { type: "image"; data: string; mimeType: string };

const textOf = (result: ToolResult | undefined): string =>
  (result?.content ?? [])
    .filter((part) => part.type === "text" && typeof part.text === "string")
    .map((part) => part.text as string)
    .join("\n");

function valueText(value: unknown): string {
  if (typeof value === "string") return value;
  return JSON.stringify(value) ?? String(value);
}

/** Values of `load()`: the chat's `codemode-store` entries, applied in order (execute.js `readCodemodeStore`). */
export function readCodemodeStore(entries: readonly unknown[]): Record<string, unknown> {
  const store = new Map<string, unknown>();
  for (const entry of entries as Entry[]) {
    if (entry?.type !== "custom" || entry.customType !== CODEMODE_STORE_ENTRY) continue;
    const data = entry.data as { set?: unknown; delete?: unknown } | undefined;
    if (!data || typeof data.set !== "object" || data.set === null || !Array.isArray(data.delete)) continue;
    for (const key of data.delete) if (typeof key === "string") store.delete(key);
    for (const [key, value] of Object.entries(data.set as Record<string, unknown>)) store.set(key, value);
  }
  return Object.fromEntries(store);
}

function formatOutput(output: OutputItem[]): OutputItem[] {
  const total = output.filter((item) => item.type === "text" && !item.console).length;
  const items: OutputItem[] = [];
  const consoleLines: string[] = [];
  let index = 0;
  for (const item of output) {
    if (item.type === "image") items.push(item);
    else if (item.console) consoleLines.push(item.text);
    else {
      index++;
      items.push({ type: "text", text: total > 1 ? `==> text ${index}/${total} <==\n${item.text}` : item.text });
    }
  }
  if (consoleLines.length) items.push({ type: "text", text: `<console_output>\n${consoleLines.join("\n")}\n</console_output>` });
  return items;
}

function joinAdjacentText(items: OutputItem[]): OutputItem[] {
  const joined: OutputItem[] = [];
  let parts: string[] = [];
  let last = "";
  const flush = () => {
    if (parts.length) joined.push({ type: "text", text: parts.join("") });
    parts = [];
    last = "";
  };
  for (const item of items) {
    if (item.type !== "text") {
      flush();
      joined.push(item);
      continue;
    }
    if (last !== "" && !last.endsWith("\n")) {
      parts.push("\n");
      last = "\n";
    }
    parts.push(item.text);
    if (item.text !== "") last = item.text;
  }
  flush();
  return joined;
}

type CallRecord = { name: string; status: "running" | "ok" | "error" | "cancelled" };

function formatError(error: { kind: string; name?: string; message: string; stack?: string }, calls: CallRecord[]): string {
  const head =
    error.kind === "script"
      ? (error.stack ?? `${error.name ?? "Error"}: ${error.message}`)
      : error.kind === "timeout"
        ? `Script timed out: ${error.message}`
        : error.kind === "aborted"
          ? `Script aborted: ${error.message}`
          : `Script sandbox failed: ${error.message}`;
  const summary = calls.length
    ? `Tool calls made before the failure (they are not undone): ${calls.map((call) => `${call.name} (${call.status})`).join(", ")}`
    : "No tool calls were made.";
  return `${head}\n\n${summary}`;
}

/** The token budget (execute.js `truncateOutput`): head and tail kept, the whole text in a temp file. */
function truncateOutput(items: OutputItem[], maxTokens: number): OutputItem[] {
  const texts = items.flatMap((item) => (item.type === "text" ? [item.text] : []));
  const combined = texts.join("\n");
  const budget = maxTokens * CHARS_PER_TOKEN;
  if (!texts.length || combined.length <= budget) return items;
  const headChars = Math.floor(budget / 2);
  const tailChars = budget - headChars;
  const removed = combined.length - headChars - tailChars;
  let text = `Warning: truncated output (original token count: ${Math.ceil(combined.length / CHARS_PER_TOKEN)})\nTotal output lines: ${combined.split("\n").length}\n\n${combined.slice(0, headChars)}…${Math.ceil(removed / CHARS_PER_TOKEN)} tokens truncated…${combined.slice(combined.length - tailChars)}`;
  try {
    const path = join(mkdtempSync(join(tmpdir(), "cypher-codemode-")), "output.txt");
    writeFileSync(path, combined, { mode: 0o600 });
    text += `\n\n[Full output: ${path} (read with offset/limit)]`;
  } catch (error) {
    text += `\n\n[Could not save the full output: ${error instanceof Error ? error.message : String(error)}]`;
  }
  return [{ type: "text", text }, ...items.filter((item) => item.type === "image")];
}

const header = (ok: boolean, startedAt: number) => `${ok ? "Script completed" : "Script failed"}\nWall time ${((performance.now() - startedAt) / 1000).toFixed(1)} seconds\nOutput:\n`;

/** Scripts are off for the chat (`/scripts off`). */
export const SCRIPTS_OFF_TEXT = "Scripts are off in this chat (/scripts on turns them back on). Call the tools directly.";

/** The `codemode` tool over the chat's Cypher tools. */
export function codemodeTool<Chat>(api: CodemodeApi, host: CodemodeHost): CypherTool<{ code: string }, Chat> {
  return {
    name: CODEMODE_TOOL,
    label: CODEMODE_TOOL,
    description: codemodeDescription(api, host.callable()),
    parameters: SCHEMA,
    promptSnippet: PROMPT_SNIPPET,
    promptGuidelines: [...PROMPT_GUIDELINES],
    // Scripts must not start other scripts.
    exposure: "model-only",
    runtimes: ["claude"],
    async handler(params, { signal, toolUseId, chat }) {
      const startedAt = performance.now();
      if (!host.enabled()) return { content: [{ type: "text", text: SCRIPTS_OFF_TEXT }], isError: true };
      let parsed: ReturnType<CodemodeApi["parseCodemodeSource"]>;
      try {
        parsed = api.parseCodemodeSource(String(params?.code ?? ""));
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        return { content: [{ type: "text", text: header(false, startedAt) }, { type: "text", text: `Script error:\n${message}\n\nThe script did not start.` }], isError: true };
      }
      const calls: CallRecord[] = [];
      const callable = host.callable();
      const samples = new Map(callable.map((tool) => [tool.name, api.renderToolSample(declaration(tool))]));
      const tools = callable.map((tool) => ({
        name: tool.name,
        description: samples.get(tool.name),
        execute: async (args: unknown, context: { signal?: AbortSignal }) => {
          const record: CallRecord = { name: tool.name, status: "running" };
          calls.push(record);
          const callSignal = context?.signal ?? signal;
          const refusal = await host.check(tool.name, args, { signal: callSignal, toolUseId });
          if (refusal) {
            record.status = "error";
            throw new Error(refusal);
          }
          let result: ToolResult;
          try {
            result = await tool.handler(args, { signal: callSignal, toolUseId, chat });
          } catch (error) {
            record.status = callSignal?.aborted ? "cancelled" : "error";
            throw error;
          }
          record.status = result.isError ? (callSignal?.aborted ? "cancelled" : "error") : "ok";
          if (outputSchemaOf(tool) && result.structuredContent !== undefined) return result.structuredContent;
          const text = textOf(result);
          if (result.isError) throw new Error(text || `Tool "${tool.name}" failed`);
          return text;
        },
      }));
      const describeTool = {
        name: "describeTool",
        spread: true,
        execute: (args: unknown) => {
          const [name] = Array.isArray(args) ? args : [];
          if (typeof name !== "string") throw new Error("describeTool() expects a tool name");
          const tool = callable.find((candidate) => candidate.name === name || api.toCodemodeIdentifier(candidate.name) === name);
          return tool ? samples.get(tool.name) : undefined;
        },
      };
      let sandbox: InstanceType<CodemodeApi["CodemodeSandbox"]> | undefined;
      let result: any;
      try {
        sandbox = new api.CodemodeSandbox({
          tools,
          globals: [describeTool],
          timeoutMs: parsed.options.timeoutMs ?? Number.POSITIVE_INFINITY,
          memoryLimitBytes: CODEMODE_MEMORY_LIMIT_BYTES,
        });
        result = await sandbox.execute(parsed.code, { signal, store: readCodemodeStore(host.entries()) });
      } finally {
        await sandbox?.close();
      }
      for (const call of calls) if (call.status === "running") call.status = "cancelled";
      const output: OutputItem[] = [...(result.output ?? [])];
      if (result.ok) {
        const { set, delete: deleted } = result.storeWrites ?? { set: {}, delete: [] };
        if (Object.keys(set).length || deleted.length) host.appendEntry(CODEMODE_STORE_ENTRY, { set, delete: deleted });
        if (result.value !== undefined) output.push({ type: "text", text: valueText(result.value) });
      }
      const items = formatOutput(output);
      if (!result.ok) items.push({ type: "text", text: `Script error:\n${formatError(result.error, calls)}` });
      const body = joinAdjacentText(truncateOutput(joinAdjacentText(items), parsed.options.maxOutputTokens ?? DEFAULT_MAX_OUTPUT_TOKENS));
      return {
        content: [{ type: "text", text: header(result.ok, startedAt) }, ...body],
        details: { calls: calls.map((call) => ({ ...call })) },
        ...(result.ok ? {} : { isError: true }),
      };
    },
  };
}
