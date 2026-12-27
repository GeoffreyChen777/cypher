// Computer Use v1 tools (docs/design/computer-use.md §2). The engine embeds
// this file, writes it beside engine-client.mjs, and loads it ONLY into normal
// interactive local macOS desktop sessions when Computer Use is active
// (`CYPHER_DESKTOP_CONTROL` / `desktopToolsModule`). Every tool is a thin call
// to the engine's `DesktopTool` RPC: the engine enforces eligibility, single-
// session locking, PID self-block, sensitive-app blocklist, per-session app and
// display approvals, read-only gating, local-only scratch screenshot storage,
// and physical Esc abort.
//
// The tools follow the shared tool module's shape (pi-runtime/tools/tool.ts,
// docs/design/runtimes.md §6.1): each descriptor carries its handler, and
// `registerPi` below is the Pi adapter. This file ships with the desktop app,
// not the Runtime, so it keeps its own copy of the few lines it needs instead
// of importing the Runtime's module: neither depends on the other's version.
import { pathToFileURL } from "node:url";
import { Type } from "typebox";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

// Desktop calls may wait on an interactive per-session per-app or display
// approval card (mirrors bot-tools.ts GATE_TIMEOUT_MS).
const CALL_TIMEOUT_MS = 11 * 60_000;
const SESSION_CONTEXT_SYMBOL = Symbol.for("cypher.pi.sessionContext.v1");

export const DESKTOP_CONTROL_PROMPT = `<computer_use>
Local macOS desktop control is active for this session (\`desktop_windows\`, \`desktop_inspect_ui\`, \`desktop_screenshot\`, \`desktop_act\`).
- Start by inspecting state: call \`desktop_windows\` and \`desktop_inspect_ui\` to discover visible windows and ephemeral AX element refs (\`e1..e150\`) before resorting to blind coordinate clicks.
- Prefer semantic AX actions (\`ax_press\`, \`ax_set_value\`) over raw pointer coordinates whenever an element has an AX ref; re-inspect if a ref becomes stale after UI changes or focus switches.
- Use \`desktop_screenshot\` when visual context is needed, and pass \`region\` (global logical screen points) to zoom into dense or small UI areas at native Retina clarity before the 1280px cap.
- Batch related sequential steps in one \`desktop_act\` call (up to 8 actions per call) when predictable; pass \`coordinateSpace: "image"\` when supplying pixel coordinates read directly from the latest screenshot.
- Each target app (and display-wide capture) requires per-session approval, Cypher and sensitive credential/auth apps are blocked, mutating actions are blocked in read-only mode, and physical \`Esc\` immediately aborts desktop control — if aborted, stop and check with the user before retrying.
</computer_use>`;

type SessionContextView = {
  chatId?: string;
  desktopControlEnabled?: boolean;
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
  call(method: string, params?: unknown, options?: { timeoutMs?: number; signal?: AbortSignal }): Promise<any>;
  close?(): void;
};

type TextContent = { type: "text"; text: string };
type ImageContent = { type: "image"; data: string; mimeType: string };
type ToolContent = TextContent | ImageContent;

/** A tool's result, as Pi and MCP both read it (pi-runtime/tools/tool.ts `ToolResult`). */
type ToolResult = { content: ToolContent[]; details?: unknown; isError?: boolean };

/** One call (pi-runtime/tools/tool.ts `ToolCall`); the engine knows the chat from CYPHER_CHAT_ID. */
type ToolCall = { signal?: AbortSignal; progress?: (update: ToolResult) => void; toolUseId: string; chat?: unknown };

/** A desktop tool in the shared module's shape (pi-runtime/tools/tool.ts `CypherTool`). */
export type DesktopTool = {
  name: string;
  label: string;
  description: string;
  parameters: unknown;
  promptSnippet?: string;
  promptGuidelines?: string[];
  /** Keep desktop tools out of codemode scripts so screenshots and approvals stay direct. */
  exposure?: "model-only";
  handler(args: unknown, call: ToolCall): Promise<ToolResult>;
};

/** The engine's `DesktopToolReply`: text metadata, optional inline base64 images, and error flag. */
type Answer = {
  text: string;
  images: Array<{ data: string; mimeType: string }>;
  isError: boolean;
};

function parseImages(raw: unknown): Array<{ data: string; mimeType: string }> {
  if (!Array.isArray(raw)) return [];
  const out: Array<{ data: string; mimeType: string }> = [];
  for (const item of raw) {
    if (!item || typeof item !== "object") continue;
    const data = (item as { data?: unknown }).data;
    const mimeType = (item as { mimeType?: unknown }).mimeType;
    if (typeof data === "string" && data.length > 0 && typeof mimeType === "string" && mimeType.length > 0) {
      out.push({ data, mimeType });
    }
  }
  return out;
}

function createDesktopCaller(sessionCtx?: SessionContextView) {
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
  return async function callDesktopTool(
    tool: string,
    args: unknown,
    toolCallId?: string,
    signal?: AbortSignal,
  ): Promise<Answer> {
    const ctx = sessionCtx ?? currentSessionCtx();
    const chatId = ctx ? ctx.chatId : process.env.CYPHER_CHAT_ID;
    const client = await engine();
    try {
      const reply = await client.call(
        "DesktopTool",
        { chatId, tool, args, toolCallId },
        { timeoutMs: CALL_TIMEOUT_MS, ...(signal ? { signal } : {}) },
      );
      return {
        text: typeof reply?.text === "string" ? reply.text : JSON.stringify(reply),
        images: parseImages(reply?.images),
        isError: reply?.isError === true,
      };
    } catch (error) {
      // A dropped socket is redialed on the next call.
      if (error instanceof Error && error.message.startsWith("Engine IPC")) connecting = undefined;
      throw error;
    }
  };
}

const standaloneDesktopTool = createDesktopCaller();

function buildResult(answer: Answer): ToolResult {
  const content: ToolContent[] = [{ type: "text", text: answer.text }];
  for (const image of answer.images) {
    content.push({ type: "image", data: image.data, mimeType: image.mimeType });
  }
  return answer.isError ? { content, details: undefined, isError: true } : { content, details: undefined };
}

function failure(value: string): ToolResult {
  return { content: [{ type: "text", text: value }], details: undefined, isError: true };
}

const MouseButtonSchema = Type.Union([Type.Literal("left"), Type.Literal("right"), Type.Literal("middle")], {
  description: 'Mouse button: "left" (default), "right", or "middle"',
});

const DesktopActionSchema = Type.Union(
  [
    Type.Object({
      type: Type.Literal("ax_press"),
      refId: Type.String({
        minLength: 1,
        description: 'Ephemeral AX element ref from desktop_inspect_ui (e.g. "e1")',
      }),
    }),
    Type.Object({
      type: Type.Literal("ax_set_value"),
      refId: Type.String({
        minLength: 1,
        description: 'Ephemeral AX element ref from desktop_inspect_ui (e.g. "e2")',
      }),
      value: Type.String({ description: "Text value to set on the AX element" }),
    }),
    Type.Object({
      type: Type.Literal("click"),
      x: Type.Number({
        description: 'Target X coordinate (global logical points, or screenshot pixels when coordinateSpace is "image")',
      }),
      y: Type.Number({
        description: 'Target Y coordinate (global logical points, or screenshot pixels when coordinateSpace is "image")',
      }),
      button: Type.Optional(MouseButtonSchema),
      clicks: Type.Optional(Type.Integer({ minimum: 1, maximum: 3, description: "Click count 1..3 (default 1)" })),
    }),
    Type.Object({
      type: Type.Literal("move_mouse"),
      x: Type.Number({ description: "Target X coordinate" }),
      y: Type.Number({ description: "Target Y coordinate" }),
    }),
    Type.Object({
      type: Type.Literal("drag"),
      fromX: Type.Number({ description: "Start X coordinate" }),
      fromY: Type.Number({ description: "Start Y coordinate" }),
      toX: Type.Number({ description: "End X coordinate" }),
      toY: Type.Number({ description: "End Y coordinate" }),
      button: Type.Optional(MouseButtonSchema),
      durationMs: Type.Optional(
        Type.Integer({ minimum: 0, maximum: 5000, description: "Drag duration in ms (default 250, max 5000)" }),
      ),
    }),
    Type.Object({
      type: Type.Literal("scroll"),
      x: Type.Number({ description: "Cursor X coordinate for the scroll event" }),
      y: Type.Number({ description: "Cursor Y coordinate for the scroll event" }),
      deltaX: Type.Integer({ description: "Horizontal scroll delta" }),
      deltaY: Type.Integer({ description: "Vertical scroll delta" }),
    }),
    Type.Object({
      type: Type.Literal("type_text"),
      text: Type.String({ description: "Unicode text to type into the focused app" }),
    }),
    Type.Object({
      type: Type.Literal("hotkey"),
      spec: Type.String({
        minLength: 1,
        description: 'Modifier + key chord (e.g. "cmd+shift+p", "ctrl+c", "opt+left", "return", "escape")',
      }),
    }),
    Type.Object({
      type: Type.Literal("wait"),
      durationMs: Type.Integer({
        minimum: 0,
        maximum: 5000,
        description: "Cancellable wait duration in ms (max 5000; physical Esc cancels immediately)",
      }),
    }),
  ],
  { description: "One desktop action to execute" },
);

const TOOLS = [
  {
    name: "desktop_windows",
    label: "Desktop windows",
    exposure: "model-only" as const,
    description:
      'List visible on-screen macOS windows in front-to-back order (action="list", default) or focus a target window by windowId (action="focus"). Cypher itself and blocked sensitive credential/auth apps are always excluded. Focusing requires per-session app approval and is blocked in read-only mode.',
    promptSnippet: "List visible macOS windows or focus a window by windowId",
    promptGuidelines: [
      "Call desktop_windows first to find windowIds and bounds before inspecting UI or clicking.",
      'action="focus" mutates focus, requires per-session app approval, and invalidates prior AX refs.',
    ],
    parameters: Type.Object({
      action: Type.Optional(
        Type.Union([Type.Literal("list"), Type.Literal("focus")], {
          description: 'Action: "list" visible windows (default) or "focus" a window by windowId',
        }),
      ),
      windowId: Type.Optional(
        Type.Integer({ minimum: 0, description: 'Target window ID (required when action is "focus")' }),
      ),
    }),
  },
  {
    name: "desktop_inspect_ui",
    label: "Inspect UI",
    exposure: "model-only" as const,
    description:
      "Read a bounded macOS Accessibility (AX) tree for a window (defaulting to the frontmost eligible window) and assign compact ephemeral element refs (e1..e150) plus a generation number for semantic desktop_act actions. Secure password fields are always redacted. Requires per-session app approval.",
    promptSnippet: "Inspect a window's bounded Accessibility tree and obtain ephemeral AX refs (e1..e150)",
    promptGuidelines: [
      "Prefer desktop_windows + desktop_inspect_ui before blind coordinate clicks.",
      "Use returned e1..e150 refs with ax_press / ax_set_value; re-inspect if a ref goes stale after UI changes, focus switches, or Esc abort.",
    ],
    parameters: Type.Object({
      windowId: Type.Optional(
        Type.Integer({
          minimum: 0,
          description: "Target window ID from desktop_windows (defaults to the frontmost eligible window)",
        }),
      ),
      maxDepth: Type.Optional(
        Type.Integer({ minimum: 1, maximum: 24, description: "Max Accessibility tree depth (default 12, max 24)" }),
      ),
      maxNodes: Type.Optional(
        Type.Integer({ minimum: 1, maximum: 1000, description: "Max Accessibility nodes to return (default 400, max 1000)" }),
      ),
      maxRefs: Type.Optional(
        Type.Integer({ minimum: 1, maximum: 150, description: "Max ephemeral AX refs e1..eN (default 150, max 150)" }),
      ),
      includeNonInteractive: Type.Optional(
        Type.Boolean({ description: "Include labeled non-interactive text/container nodes (default true)" }),
      ),
    }),
  },
  {
    name: "desktop_screenshot",
    label: "Desktop screenshot",
    exposure: "model-only" as const,
    description:
      "Capture a redacted macOS screenshot of a single window (windowId) or display (displayId, or main display when both omitted) via ScreenCaptureKit, downscaled to <= 1280px with exact coordinateSpace metadata. Pass region (global logical screen points) to zoom into dense UI at native Retina resolution before the 1280px cap. Cypher and sensitive apps are excluded; images stay local-only. Requires per-session app or display approval.",
    promptSnippet: "Capture a local-only redacted window or display screenshot (supports logical region zoom)",
    promptGuidelines: [
      "Use region (x, y, width, height in global logical screen points) to zoom in on dense or small UI elements at native Retina clarity.",
      'Returned coordinateSpace maps screenshot pixels to logical screen points (or pass coordinateSpace: "image" to desktop_act).',
    ],
    parameters: Type.Object({
      windowId: Type.Optional(
        Type.Integer({ minimum: 0, description: "Capture one window by windowId (mutually exclusive with displayId)" }),
      ),
      displayId: Type.Optional(
        Type.Integer({
          minimum: 0,
          description: "Capture a display by displayId (omit both windowId and displayId for the main display)",
        }),
      ),
      region: Type.Optional(
        Type.Object(
          {
            x: Type.Number({ description: "Top-left X in global logical screen points" }),
            y: Type.Number({ description: "Top-left Y in global logical screen points" }),
            width: Type.Number({ exclusiveMinimum: 0, description: "Width in logical points (> 0)" }),
            height: Type.Number({ exclusiveMinimum: 0, description: "Height in logical points (> 0)" }),
          },
          {
            description:
              "Optional sub-rectangle in global logical screen points to zoom into at native Retina density before the 1280px cap",
          },
        ),
      ),
      maxDimension: Type.Optional(
        Type.Integer({ minimum: 1, maximum: 1280, description: "Longest output edge in pixels (default and max 1280)" }),
      ),
      format: Type.Optional(
        Type.Union([Type.Literal("png"), Type.Literal("jpeg")], {
          description: 'Image format: "png" (default) or "jpeg"',
        }),
      ),
      jpegQuality: Type.Optional(
        Type.Number({ minimum: 0, maximum: 1, description: 'JPEG quality 0.0..1.0 when format is "jpeg" (default 0.85)' }),
      ),
      includeCursor: Type.Optional(
        Type.Boolean({ description: "Include the mouse cursor in the capture (default false)" }),
      ),
    }),
  },
  {
    name: "desktop_act",
    label: "Desktop action",
    exposure: "model-only" as const,
    description:
      "Execute one desktop action (`action`) or an ordered batch of 1..8 actions (`actions`): semantic AX actions (`ax_press`, `ax_set_value`), pointer actions (`click`, `move_mouse`, `drag`, `scroll`), keyboard input (`type_text`, `hotkey`), and cancellable `wait` (<= 5000ms). Validates the full batch upfront and stops immediately on error, blocked target, or physical Esc abort. Blocked in read-only mode; requires per-session app approval.",
    promptSnippet: "Run 1..8 sequential desktop actions (AX press/set_value, click/drag/scroll, type_text/hotkey, wait)",
    promptGuidelines: [
      "Prefer ax_press and ax_set_value using refs from desktop_inspect_ui over raw coordinate clicks whenever possible.",
      "Batch related sequential steps into a single actions array (up to 8 actions) when the sequence is predictable.",
      "Respect physical Esc aborts: if a call returns an Esc/abort error, stop immediately and check with the user before taking further desktop actions.",
    ],
    parameters: Type.Object({
      actions: Type.Optional(
        Type.Array(DesktopActionSchema, {
          minItems: 1,
          maxItems: 8,
          description: "Ordered batch of 1..8 actions to execute sequentially (mutually exclusive with action)",
        }),
      ),
      action: Type.Optional(DesktopActionSchema),
      coordinateSpace: Type.Optional(
        Type.Union([Type.Literal("screen"), Type.Literal("image")], {
          description:
            'Coordinate space for pointer actions: "screen" (global logical screen points, default) or "image" (pixels in the latest desktop_screenshot)',
        }),
      ),
      expectedGeneration: Type.Optional(
        Type.Integer({
          minimum: 0,
          description: "Optional AX snapshot generation from desktop_inspect_ui to guard against stale refs",
        }),
      ),
    }),
  },
];

function buildDesktopDescriptors(callDesktopTool: ReturnType<typeof createDesktopCaller>): DesktopTool[] {
  return TOOLS.map((tool) => ({
    ...tool,
    async handler(args: unknown, { signal, toolUseId }: ToolCall): Promise<ToolResult> {
      try {
        const answer = await callDesktopTool(tool.name, args ?? {}, toolUseId, signal);
        return buildResult(answer);
      } catch (error) {
        return failure(`${tool.label} failed: ${error instanceof Error ? error.message : String(error)}`);
      }
    },
  }));
}

/** Every Computer Use v1 tool with its handler: one `DesktopTool` call to the engine. */
export const DESKTOP_TOOL_DESCRIPTORS: DesktopTool[] = buildDesktopDescriptors(standaloneDesktopTool);

/** The Pi adapter (as pi-runtime/tools/pi.ts): the descriptor's model-facing fields, and `execute` calling its handler. */
function registerPi(pi: ExtensionAPI, tools: readonly DesktopTool[]): void {
  for (const { handler, ...definition } of tools) {
    pi.registerTool({
      ...definition,
      execute: (id: string, params: unknown, signal?: AbortSignal, onUpdate?: (update: ToolResult) => void) =>
        handler(params, { signal, progress: onUpdate, toolUseId: id }),
    } as any);
  }
}

export default function cypherDesktopTools(pi: ExtensionAPI): void {
  const sessionCtx = currentSessionCtx();
  const enabled = sessionCtx
    ? sessionCtx.desktopControlEnabled === true && Boolean(sessionCtx.chatId)
    : Boolean(process.env.CYPHER_DESKTOP_CONTROL && process.env.CYPHER_CHAT_ID);
  if (!enabled) return;
  const descriptors = sessionCtx ? buildDesktopDescriptors(createDesktopCaller(sessionCtx)) : DESKTOP_TOOL_DESCRIPTORS;
  const offered = sessionCtx?.lockedTools
    ? descriptors.filter((tool) => sessionCtx.lockedTools!.includes(tool.name))
    : descriptors;
  registerPi(pi, offered);
}
