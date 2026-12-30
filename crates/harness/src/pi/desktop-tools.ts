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
import { closeSync, readSync } from "node:fs";
import { Type } from "typebox";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

// Desktop calls may wait on an interactive per-session per-app or display
// approval card (mirrors bot-tools.ts GATE_TIMEOUT_MS).
const CALL_TIMEOUT_MS = 11 * 60_000;
const SESSION_CONTEXT_SYMBOL = Symbol.for("cypher.pi.sessionContext.v1");

export const DESKTOP_RUN_PROMPT = `<computer_use>
Local macOS desktop control is available via \`desktop_run\` (\`goal\`, optional \`app\`, optional \`maxSteps\` default 25, max 40, optional \`backgroundOnly\`).
- Delegate macOS GUI or app tasks to \`desktop_run\` with a clear, self-contained \`goal\` (and \`app\` when targeting a specific app) instead of running \`bash open -a\` or asking the user to click manually.
- Do NOT fall back to \`bash\` with \`osascript\`, AppleScript, JXA, or UI scripting to drive macOS apps when Computer Use is enabled — use \`desktop_run\`, and report any failure honestly.
- Execution is background-first and automatically falls back to foreground/system mouse and keyboard input when needed under normal session approval. Pass \`backgroundOnly: true\` only when the user asks not to activate windows or move the cursor.
- System privacy/permission prompts pause automatically for the user and resume once handled; never bypass a blocker or treat an unverified run as complete — report the actual observed outcome.
- Cypher and sensitive credential/auth apps are blocked, mutating actions are blocked in read-only mode, and physical \`Esc\` immediately aborts desktop control — if aborted, stop and check with the user before retrying.
</computer_use>`;

export const DESKTOP_CONTROL_PROMPT = `<computer_use>
Local macOS desktop control is active for this session (\`desktop_windows\`, \`desktop_inspect_ui\`, \`desktop_screenshot\`, \`desktop_act\`).
- Launch or attach to apps with \`desktop_windows\` (\`action: "open_app"\`, \`appName\` and/or \`bundleId\`, \`observe: true\` to get an initial window screenshot and AX outline in one call) instead of \`bash open -a\`. Multi-window apps bind the preferred window automatically and list other \`visibleWindowIds\` so you can switch with \`action: "focus"\` if needed.
- Do NOT fall back to \`bash\` with \`osascript\`, AppleScript, JXA, or UI scripting to drive macOS apps when Computer Use is enabled — use the \`desktop_*\` tools, and report any failure honestly.
- Omit \`focusMode\` for automatic 3-tier execution: semantic AX (\`ax_press\`, \`ax_set_value\`, \`ax_menu\`) -> background window input -> automatic foreground/system fallback when needed under normal session approval. Pass \`focusMode: "background"\` only when asked never to activate windows or move the cursor.
- Prefer \`ax_press\` / \`ax_set_value\` (with \`expectedGeneration\` from the latest AX observation) or \`ax_menu\` (e.g. \`path: ["Format", "Bulleted List"]\`) when available. When a screenshot is active, compact AX \`outline\` lines include exact image-pixel centers \` @(x,y)\` for interactive, ref-bearing, \`[disabled]\`, row, and cell controls (\`coordinateSpace\` defaults to \`"image"\` and \`expectedGeneration\` is NOT needed for coordinate actions) — click/scroll/drag a control's \`@(x,y)\` directly instead of guessing pixels; batch short predictable sequences (1..8 actions, e.g. click -> type_text -> Return) and stop to verify after state changes.
- \`type_text\` supports Unicode, multiline text, and emoji directly (omit \`paste\` or set false). For \`scroll\`, \`deltaX\`/\`deltaY\` are in **pixels** (negative \`deltaY\` scrolls down to reveal lower content; use ~\`-250\` to \`-500\` pixels for a normal scroll step rather than tiny \`-5\`/\`-10\` deltas).
- Do NOT append long \`wait\` actions — use \`maxSettleMs\` instead. Mutating \`desktop_act\` batches return BOTH a post-action screenshot AND a refreshed compact AX \`outline\` + new \`generation\` by default (\`screenshotAfter: true\`, \`inspectAfter: true\`). Do NOT call \`desktop_inspect_ui\` right after \`desktop_act\` when the returned \`outline\` already contains the controls/text you need; and on Antigravity (where screenshots are offloaded to files), skip calling \`read_file\` whenever the refreshed AX \`outline\` (including \`@(x,y)\` coordinates) already confirms the outcome and gives the next ref or target coordinate — only call \`read_file\` when visual layout or non-AX imagery is actually needed. Use \`desktop_screenshot\` with a logical \`region\` when you need a zoomed Retina view.
- If a call returns \`not_sent_reobserve\` or \`resumed_reobserve\`, continue from the fresh observation without replaying old actions; if \`user_active\`, pause briefly or ask before retrying. Never choose or dismiss a system privacy/permission prompt — wait for the automatic pause/resume flow.
- Resilience & fallback: on transient recovery errors (\`surface.unverified\`, \`window.unbound\`, \`not_sent_reobserve\`, \`pointer.obscured\`, \`ax.invalid-ref\`), re-observe once (\`desktop_windows\` \`open_app\` or \`desktop_inspect_ui\`) and continue with fresh coordinates/refs or switch path (\`ax_press\`, hotkey, or scroll) instead of giving up or repeating a failing coordinate. If the current AX outline or screenshot already presents the complete read-only answer requested, verify and report it directly rather than clicking extra controls that may open unnecessary sheets/popovers.
- Each target app requires per-session approval (persists across turns in this session), Cypher and sensitive credential/auth apps are blocked, mutating actions are blocked in read-only mode, and physical \`Esc\` immediately aborts desktop control — if aborted, stop and check with the user before retrying.
</computer_use>`;

export const PRUNED_SCREENSHOT_PLACEHOLDER = "[earlier screenshot pruned; see action log]";
export const DEFAULT_DESKTOP_IMAGE_WINDOW = 2;

export function parseDesktopImageWindow(raw: unknown): number | undefined {
  if (typeof raw === "number") {
    if (!Number.isFinite(raw) || raw < 0) return undefined;
    return Math.floor(raw);
  }
  if (typeof raw === "string") {
    const trimmed = raw.trim();
    if (!trimmed) return undefined;
    const parsed = Number(trimmed);
    if (!Number.isFinite(parsed) || parsed < 0) return undefined;
    return Math.floor(parsed);
  }
  return undefined;
}

function isImageContentBlock(block: unknown): boolean {
  if (!block || typeof block !== "object") return false;
  const record = block as Record<string, unknown>;
  const type = record.type;
  if (type === "image" || type === "image_url" || type === "input_image") return true;
  if (record.inlineData && typeof record.inlineData === "object") {
    const mime = (record.inlineData as Record<string, unknown>).mimeType;
    if (typeof mime === "string" && mime.toLowerCase().startsWith("image/")) return true;
  }
  return false;
}

function isPrunableMessageRole(role: unknown): boolean {
  return role === "toolResult" || role === "tool" || role === "user";
}

function unwrapMessageObject(entry: unknown): Record<string, unknown> | undefined {
  if (!entry || typeof entry !== "object") return undefined;
  const record = entry as Record<string, unknown>;
  if (typeof record.role === "string") return record;
  if (record.type === "message" && record.message && typeof record.message === "object") {
    const inner = record.message as Record<string, unknown>;
    if (typeof inner.role === "string") return inner;
  }
  return undefined;
}

function countImagesInContent(content: unknown): number {
  if (!Array.isArray(content)) return 0;
  let count = 0;
  for (const block of content) {
    if (isImageContentBlock(block)) {
      count += 1;
    } else if (block && typeof block === "object" && (block as Record<string, unknown>).type === "tool_result") {
      count += countImagesInContent((block as Record<string, unknown>).content);
    }
  }
  return count;
}

function pruneContentBlocksReverse(
  content: readonly unknown[],
  state: { remaining: number },
): { content: unknown[]; changed: boolean } {
  const out = content.slice();
  let changed = false;
  for (let i = out.length - 1; i >= 0; i--) {
    const block = out[i];
    if (isImageContentBlock(block)) {
      if (state.remaining > 0) {
        state.remaining -= 1;
      } else {
        out[i] = { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER };
        changed = true;
      }
      continue;
    }
    if (block && typeof block === "object") {
      const record = block as Record<string, unknown>;
      if (record.type === "tool_result" && Array.isArray(record.content)) {
        const nested = pruneContentBlocksReverse(record.content, state);
        if (nested.changed) {
          out[i] = { ...record, content: nested.content };
          changed = true;
        }
      }
    }
  }
  return changed ? { content: out, changed: true } : { content: content as unknown[], changed: false };
}

/**
 * Pure sliding-window screenshot pruner for dedicated `desktop_run` sub-loops.
 *
 * Scans user/tool-result messages in reverse chronological order, keeps the latest
 * `keepLatest` screenshot image blocks intact, and replaces older image blocks with
 * `{ type: "text", text: "[earlier screenshot pruned; see action log]" }`.
 *
 * Never mutates input messages or touches system prompts, tool definitions, text/tool_use
 * blocks, or preserved-thinking blocks (`thinking`, `redacted_thinking`, reasoning signatures).
 */
export function pruneOldDesktopScreenshots<T>(
  messages: readonly T[],
  keepLatest: number = DEFAULT_DESKTOP_IMAGE_WINDOW,
): T[] {
  if (!Array.isArray(messages) || messages.length === 0) return messages as T[];
  const normalizedKeep =
    typeof keepLatest === "number" && Number.isFinite(keepLatest) && keepLatest >= 0
      ? Math.floor(keepLatest)
      : DEFAULT_DESKTOP_IMAGE_WINDOW;

  let totalImages = 0;
  for (const entry of messages) {
    const msg = unwrapMessageObject(entry);
    if (!msg || !isPrunableMessageRole(msg.role)) continue;
    totalImages += countImagesInContent(msg.content);
  }
  if (totalImages <= normalizedKeep) return messages as T[];

  const state = { remaining: normalizedKeep };
  const out = messages.slice();
  let changed = false;
  for (let i = out.length - 1; i >= 0; i--) {
    const entry = out[i];
    const msg = unwrapMessageObject(entry);
    if (!msg || !isPrunableMessageRole(msg.role) || !Array.isArray(msg.content)) continue;
    const pruned = pruneContentBlocksReverse(msg.content, state);
    if (!pruned.changed) continue;
    changed = true;
    if (entry === msg) {
      out[i] = { ...msg, content: pruned.content } as T;
    } else {
      out[i] = { ...(entry as Record<string, unknown>), message: { ...msg, content: pruned.content } } as T;
    }
  }
  return changed ? out : (messages as T[]);
}

type DesktopControlMode = "direct" | "run";

type SessionContextView = {
  chatId?: string;
  desktopGrant?: string;
  desktopControlEnabled?: boolean;
  desktopControlMode?: DesktopControlMode;
  desktopImageWindow?: number;
  env?: Readonly<Record<string, string | undefined>>;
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
    const grant = ctx ? ctx.desktopGrant : standaloneGrant;
    const client = await engine();
    try {
      const reply = await client.call(
        "DesktopTool",
        { chatId, tool, args, toolCallId, ...(grant ? { desktopGrant: grant } : {}) },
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

// Consume the standalone handoff once; multiplexed sessions never borrow ambient authority.
function consumeGrant(): string | undefined {
  const fd = Number(process.env.CYPHER_DESKTOP_GRANT_FD);
  delete process.env.CYPHER_DESKTOP_GRANT_FD;
  if (!Number.isSafeInteger(fd) || fd < 3 || currentSessionCtx()) return;
  const bytes = Buffer.alloc(36);
  try {
    if (readSync(fd, bytes, 0, bytes.length, null) !== bytes.length) return;
    return bytes.toString("ascii");
  } catch {
    return;
  } finally {
    bytes.fill(0);
    try { closeSync(fd); } catch { /* missing/closed descriptor fails closed */ }
  }
}
const standaloneGrant = consumeGrant();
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

const ActionTypeSchema = Type.Union(
  [
    Type.Literal("ax_press"),
    Type.Literal("ax_set_value"),
    Type.Literal("ax_menu"),
    Type.Literal("click"),
    Type.Literal("move_mouse"),
    Type.Literal("drag"),
    Type.Literal("scroll"),
    Type.Literal("type_text"),
    Type.Literal("hotkey"),
    Type.Literal("wait"),
  ],
  {
    description:
      'Action type: "ax_press" | "ax_set_value" | "ax_menu" | "click" | "move_mouse" | "drag" | "scroll" | "type_text" | "hotkey" | "wait"',
  },
);

const DesktopActionSchema = Type.Object(
  {
    type: ActionTypeSchema,
    refId: Type.Optional(
      Type.String({
        minLength: 1,
        description: 'AX ref (e.g. "e1"); supply expectedGeneration at top level. [ax_press only] requires one ax_press by itself.',
      }),
    ),
    value: Type.Optional(Type.String({ description: "Text value to set on the AX element, for ax_set_value" })),
    path: Type.Optional(
      Type.Array(Type.String({ minLength: 1 }), {
        minItems: 1,
        maxItems: 8,
        description: 'Native macOS menu bar path (e.g. ["Format", "Bulleted List"]), for ax_menu',
      }),
    ),
    x: Type.Optional(
      Type.Number({
        description:
          "Target X coordinate (image pixels when a screenshot is active or coordinateSpace='image', else global logical points), for click / move_mouse / scroll",
      }),
    ),
    y: Type.Optional(
      Type.Number({
        description:
          "Target Y coordinate (image pixels when a screenshot is active or coordinateSpace='image', else global logical points), for click / move_mouse / scroll",
      }),
    ),
    button: Type.Optional(MouseButtonSchema),
    clicks: Type.Optional(
      Type.Integer({ minimum: 1, maximum: 3, description: "Click count 1..3 (default 1), for click" }),
    ),
    fromX: Type.Optional(Type.Number({ description: "Start X coordinate, for drag" })),
    fromY: Type.Optional(Type.Number({ description: "Start Y coordinate, for drag" })),
    toX: Type.Optional(Type.Number({ description: "End X coordinate, for drag" })),
    toY: Type.Optional(Type.Number({ description: "End Y coordinate, for drag" })),
    deltaX: Type.Optional(
      Type.Integer({
        description:
          "Horizontal scroll delta in pixels (default 0; negative scrolls right, positive scrolls left; use ~250..500 px for a normal step), for scroll",
      }),
    ),
    deltaY: Type.Optional(
      Type.Integer({
        description:
          "Vertical scroll delta in pixels (default 0; negative scrolls down to reveal lower content, positive scrolls up; use ~-250 to -500 px for a normal scroll step rather than tiny -5/-10 deltas), for scroll",
      }),
    ),
    text: Type.Optional(Type.String({ description: "Unicode text to type into the focused app, for type_text" })),
    paste: Type.Optional(
      Type.Boolean({
        description:
          "Omit or set false for targeted Unicode chunks including multiline and emoji. true is unsupported and rejects the whole batch before input.",
      }),
    ),
    spec: Type.Optional(
      Type.String({
        minLength: 1,
        description: 'Modifier + key chord (e.g. "cmd+shift+p", "cmd+b", "return", "escape"), for hotkey',
      }),
    ),
    durationMs: Type.Optional(
      Type.Integer({
        minimum: 0,
        maximum: 5000,
        description:
          "Duration in ms (max 5000; cancellable by Esc), for drag (default 250) or rare mid-batch wait. Do NOT append trailing wait for page loads or UI transitions — pass top-level maxSettleMs instead",
      }),
    ),
  },
  {
    description: "One desktop action to execute (supply the fields required by `type`)",
    additionalProperties: true,
  },
);

const BrowserUrlSchema = Type.String({
  minLength: 1, maxLength: 200,
  description: "Exact public https://host/path for isolated headless Chrome. No query, fragment, credentials, private hosts or sensitive content. Offline self-contained HTML only; no external resources, redirects or network submission.",
});
const TOOLS = [
  {
    name: "desktop_windows",
    label: "Desktop windows",
    exposure: "model-only" as const,
    description:
      'List visible on-screen macOS windows in front-to-back order (action="list", default), focus a target window by windowId (action="focus"), or launch/attach to a macOS application by appName and/or bundleId (action="open_app", automatically binding its preferred window and returning visibleWindowIds when multiple windows exist). Pass observe=true (automatic default inside desktop_run sub-runs) on open_app/focus to immediately return an initial window JPEG screenshot and compact AX outline in the same call. Use action="open_app" instead of sandboxed `bash open -a`. Cypher itself and blocked sensitive credential/auth apps are always excluded/blocked. Focusing and open_app require per-session app approval and are blocked in read-only mode.',
    promptSnippet: "List, bind, focus, or open macOS windows and apps.",
    promptGuidelines: [
      'Use desktop_windows with action="open_app" (appName and/or bundleId) to launch or attach to a macOS app instead of running bash open -a.',
      'Pass observe=true on action="open_app" or action="focus" (automatic inside desktop_run) to receive the initial window screenshot and compact AX outline in one round trip.',
      'When an app has multiple visible windows, open_app binds the preferred window automatically and lists visibleWindowIds so you can switch with action="focus" if needed.',
      'action="focus" and action="open_app" require per-session app approval and are blocked in read-only mode.',
    ],
    parameters: Type.Object({
      action: Type.Optional(
        Type.Union([Type.Literal("list"), Type.Literal("focus"), Type.Literal("open_app"), Type.Literal("open_browser"), Type.Literal("observe_browser"), Type.Literal("close_browser")], {
          description:
            'Window action: "list" (default), "focus", or "open_app".',
        }),
      ),
      url: Type.Optional(BrowserUrlSchema),
      windowId: Type.Optional(
        Type.Integer({ minimum: 0, description: 'Target window ID (required when action is "focus")' }),
      ),
      appName: Type.Optional(
        Type.String({
          minLength: 1,
          description: 'Application display name (e.g. "Safari", "Notes"), for action="open_app"',
        }),
      ),
      bundleId: Type.Optional(
        Type.String({
          minLength: 1,
          description: 'macOS bundle identifier (e.g. "com.apple.Safari"), for action="open_app"',
        }),
      ),
      activate: Type.Optional(
        Type.Boolean({
          description:
            'For open_app omit for normal non-activating attach. Explicit false also forbids later automatic takeover. Check actual activated in the reply.',
        }),
      ),
      focusMode: Type.Optional(
        Type.Union([Type.Literal("background"), Type.Literal("foreground")], {
          description:
            'Optional focus mode for action="open_app": "background" (default, non-activating) or "foreground" (bring to front)',
        }),
      ),
      waitMs: Type.Optional(Type.Integer({ minimum: 0, maximum: 5000, description: "Wait for an unambiguous opened window (default 3000 ms)" })),
      observe: Type.Optional(
        Type.Boolean({
          description:
            'When true (default inside desktop_run sub-runs, false in direct mode), capture an initial window JPEG screenshot and compact AX outline immediately after action="open_app" or action="focus"',
        }),
      ),
    }),
  },
  {
    name: "desktop_inspect_ui",
    label: "Inspect UI",
    exposure: "model-only" as const,
    description:
      "Read the verified interactive surface of a window (binding, focused or sole visible window; otherwise specify windowId). A blocking sheet/dialog can replace the requested windowId. Returns a byte-budgeted compact AX outline (with exact image-pixel center coordinates @(x,y) for interactive/ref-bearing/disabled/row/cell controls when a matching screenshot is active), ephemeral refs (e1..e150), and generation for semantic desktop_act actions. Pass verbose=true only for the full structured tree. Secure password fields are redacted. Requires app approval.",
    promptSnippet: "Inspect a window's compact Accessibility outline (with @(x,y) image coordinates) and obtain ephemeral AX refs (e1..e150)",
    promptGuidelines: [
      "Prefer desktop_inspect_ui when you need a deeper/custom AX tree or after switching windows; mutating desktop_act already returns a refreshed compact AX outline and generation by default, so skip calling desktop_inspect_ui immediately after desktop_act when that outline already has what you need.",
      "Use returned e1..e150 refs with ax_press / ax_set_value, or use exact @(x,y) image-pixel centers directly with click/scroll/drag when a control is [disabled] or needs coordinate input; re-inspect if a ref goes stale after UI changes, focus switches, or Esc abort.",
    ],
    parameters: Type.Object({
      windowId: Type.Optional(
        Type.Integer({
          minimum: 0,
          description: "Target window ID from desktop_windows (defaults to the binding, then a focused or sole visible window)",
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
      verbose: Type.Optional(
        Type.Boolean({
          description: "Include full structured AX node tree JSON in addition to compact outline (default false)",
        }),
      ),
    }),
  },
  {
    name: "desktop_screenshot",
    label: "Desktop screenshot",
    exposure: "model-only" as const,
    description:
      'Capture a redacted macOS screenshot of a single window (windowId) or display (displayId, or main display when both omitted) via ScreenCaptureKit, downscaled to <= 1280px with exact coordinateSpace metadata. Defaults to compact JPEG (quality 0.78) for full captures and lossless PNG for zoomed `region` captures. Note that `desktop_act` already captures a post-action screenshot by default, so call `desktop_screenshot` only for initial observation, window switches, or zoomed `region` views. Cypher and sensitive apps are excluded; images stay local-only. Requires per-session app or display approval.',
    promptSnippet: "Capture a local-only redacted window or display screenshot (supports logical region zoom)",
    promptGuidelines: [
      "Use region (x, y, width, height in global logical screen points) to zoom in on dense or small UI elements at native Retina clarity (defaults to lossless PNG).",
      "After capturing a screenshot, desktop_act defaults coordinateSpace to \"image\" automatically so you can pass image pixel coordinates directly.",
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
          description:
            'Image format: defaults to "jpeg" (quality 0.78) for full window/display captures, or "png" when region zoom is requested',
        }),
      ),
      jpegQuality: Type.Optional(
        Type.Number({ minimum: 0.05, maximum: 1, description: 'JPEG quality 0.05..1.0 when format is "jpeg" (default 0.78)' }),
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
      'Execute one desktop action (`action`) or an ordered batch of 1..8 actions (`actions`): semantic AX actions (`ax_press`, `ax_set_value`, `ax_menu`), pointer actions (`click`, `move_mouse`, `drag`, `scroll` in pixels), keyboard input (`type_text`, `hotkey`), and rare mid-batch cancellable `wait` (<= 5000ms). Omit `focusMode` for automatic 3-tier execution (semantic AX -> background window events -> automatic foreground/system fallback when needed under normal session approval). Explicit `focusMode: "background"` strictly forbids window activation and cursor movement. A mutating batch defaults to BOTH `screenshotAfter: true` AND `inspectAfter: true`, returning a post-action JPEG screenshot plus a refreshed compact AX `outline` and new `generation` in parallel — skip calling `desktop_inspect_ui` (and skip `read_file` on offloaded screenshots) when the returned `outline` already confirms the result and provides the next ref. When `coordinateSpace` is omitted, pointer coordinates default to `"image"` (pixels in the latest screenshot) if a screenshot is active, falling back to `"screen"` before any capture. Blocked in read-only mode; requires per-session app approval.',
    promptSnippet:
      "Dispatch 1..8 desktop actions with automatic AX -> background -> system fallback and parallel post-action screenshot + AX outline refresh. AX refs require expectedGeneration.",
    promptGuidelines: [
      "Omit focusMode for automatic 3-tier routing inside the approved scope; pass focusMode='background' only when asked never to activate windows or move the cursor.",
      "Prefer ax_press / ax_set_value (with expectedGeneration from the latest AX observation, including the previous desktop_act outline) or ax_menu for native macOS menu bar commands when available.",
      "Coordinate actions (click, drag, scroll, type_text, hotkey) do NOT need expectedGeneration; use exact @(x,y) image-pixel centers from the AX outline directly when clicking/scrolling controls (including [disabled] fields). scroll deltaX/deltaY are in pixels (negative deltaY scrolls down; use ~-250 to -500 px for a normal step). Batch short predictable sequences (e.g. click -> type_text -> Return, up to 8 actions) and verify from the returned outline/screenshot.",
      "Mutating desktop_act returns BOTH a post-action screenshot and a refreshed AX outline (with @(x,y) image coordinates) + generation by default (inspectAfter=true). Do NOT call desktop_inspect_ui right after desktop_act when the outline already has the controls/text you need, and skip read_file on offloaded screenshots unless visual layout or non-AX imagery is needed.",
      'When coordinateSpace is omitted, pointer coordinates default to "image" whenever a screenshot is active in the session (or pass "screen" explicitly for global logical points).',
      "If a call returns not_sent_reobserve, resumed_reobserve, or a transient recovery error (surface.unverified, window.unbound, pointer.obscured, ax.invalid-ref), re-observe once and continue from the fresh observation or switch interaction path (ax_press / hotkey / scroll) without replaying old actions; if user_active, pause briefly before retrying.",
      "Respect physical Esc aborts: if a call returns an Esc/abort error, stop immediately and check with the user before taking further desktop actions.",
    ],
    parameters: Type.Object({
      target: Type.Optional(Type.Literal("isolated_browser", {
        description: "Legacy isolated-browser target (optional).",
      })),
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
            'Coordinate space for pointer actions: defaults to "image" (pixels in the latest screenshot) when a screenshot is active in this session, or "screen" (global logical points) before any screenshot has been captured',
        }),
      ),
      focusMode: Type.Optional(
        Type.Union([Type.Literal("background"), Type.Literal("foreground")], {
          description:
            'Omit for automatic 3-tier routing (AX -> background -> foreground/system fallback when needed). Explicit "background" forbids activation and cursor movement.',
        }),
      ),
      expectedGeneration: Type.Optional(
        Type.Integer({
          minimum: 0,
          description: "Required ONLY for AX ref actions (ax_press and ax_set_value, using the generation from the same desktop_inspect_ui observation). Not needed for coordinate clicks, typing, scrolling, or hotkeys.",
        }),
      ),
      screenshotAfter: Type.Optional(
        Type.Boolean({
          description:
            "Capture and return a compact post-action JPEG screenshot after the batch succeeds (default true for mutating batches; set false to skip)",
        }),
      ),
      inspectAfter: Type.Optional(
        Type.Boolean({
          description:
            "Refresh and return a compact post-action AX outline and new generation in parallel with the screenshot after the batch succeeds (defaults to true for mutating batches when screenshotAfter is true, false for pure wait batches or when screenshotAfter is false; set true with screenshotAfter=false for AX-only refresh, or false to skip)",
        }),
      ),
      settleMs: Type.Optional(
        Type.Integer({
          minimum: 0,
          maximum: 5000,
          description:
            "Settle budget including trailing waits: up to 1200ms adaptive Smart Settle when an approved display stream is active; otherwise bounded fallback delay (default 200ms, capped at 350ms) or background delay 180ms (cap 300ms). 0 skips.",
        }),
      ),
      maxSettleMs: Type.Optional(
        Type.Integer({
          minimum: 0,
          maximum: 5000,
          description: "Alias for settleMs: upper bound for adaptive Smart Settle when display stream is active (0..5000; capped at 350ms in fallback_sleep without stream; cancellable by Esc)",
        }),
      ),
    }),
  },
];

const RUN_TOOLS = [
  {
    name: "desktop_run",
    label: "Desktop run",
    exposure: "model-only" as const,
    description:
      "Delegate a local macOS GUI or application task to this session's dedicated fast desktop actor. Shares the session's desktop lock, per-session app approvals (which persist across turns), and physical Esc abort, and returns a concise factual summary, step/action log, and an inline recovery image on errors, interruption, or step limits. Do NOT fall back to bash with osascript, AppleScript, JXA, or UI scripting to drive apps — use desktop_run and report any desktop tool failure honestly to the user. Blocked for Cypher and sensitive credential/auth apps; mutating actions are blocked in read-only mode.",
    promptSnippet: "Delegate a local macOS GUI/app task to the dedicated fast desktop actor",
    promptGuidelines: [
      "Give a clear, self-contained `goal` describing the desired outcome and what to observe or report back.",
      "Supply `app` when targeting a specific macOS application so the desktop actor opens or attaches to it first.",
      "Pass `backgroundOnly: true` only when the user asks not to activate windows or move the cursor.",
      "Do NOT fall back to bash with osascript, AppleScript, JXA, or UI scripting to drive apps; if desktop_run fails, report the error honestly to the user.",
      "Respect physical Esc aborts: if desktop_run reports aborted, stop and check with the user before retrying.",
      "System permission prompts pause automatically for the user and resume once handled; do not start another run to bypass a blocker.",
    ],
    parameters: Type.Object({
      browserUrl: Type.Optional(BrowserUrlSchema),
      backgroundOnly: Type.Optional(Type.Boolean({
        description: "Restrict native actions to background delivery when the user forbids interruption. Cannot grant input or be combined with browserUrl.",
      })),
      goal: Type.String({
        minLength: 1,
        description: "Clear, self-contained desktop goal to accomplish and summarize back",
      }),
      app: Type.Optional(
        Type.String({
          minLength: 1,
          description: 'Optional target macOS application name or bundle id (e.g. "Safari", "Notes", "com.apple.Notes")',
        }),
      ),
      maxSteps: Type.Optional(
        Type.Integer({
          minimum: 1,
          maximum: 40,
          description: "Maximum desktop tool steps allowed for the sub-runner (default 25, max 40)",
        }),
      ),
    }),
  },
];

function buildToolDescriptors(
  definitions: readonly (typeof TOOLS)[number][] | readonly (typeof RUN_TOOLS)[number][],
  callDesktopTool: ReturnType<typeof createDesktopCaller>,
): DesktopTool[] {
  return definitions.map((tool) => ({
    ...tool,
    async handler(args: unknown, { signal, toolUseId }: ToolCall): Promise<ToolResult> {
      try {
        const answer = await callDesktopTool(tool.name, args ?? {}, toolUseId, signal);
        return buildResult(answer);
      } catch {
        return failure(`${tool.label} failed: desktop RPC unavailable or interrupted`);
      }
    },
  }));
}

/** Every direct Computer Use v1 tool with its handler: one `DesktopTool` call to the engine. */
export const DESKTOP_TOOL_DESCRIPTORS: DesktopTool[] = buildToolDescriptors(TOOLS, standaloneDesktopTool);

/** Mode B delegated Computer Use tool (`desktop_run`) with its handler. */
export const DESKTOP_RUN_TOOL_DESCRIPTORS: DesktopTool[] = buildToolDescriptors(RUN_TOOLS, standaloneDesktopTool);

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

function resolveDesktopMode(sessionCtx?: SessionContextView): DesktopControlMode | undefined {
  if (sessionCtx) {
    if (sessionCtx.desktopControlEnabled !== true || !sessionCtx.chatId) return undefined;
    if (sessionCtx.desktopControlMode === "run" || sessionCtx.desktopControlMode === "direct") {
      return sessionCtx.desktopControlMode;
    }
    const raw = sessionCtx.env?.CYPHER_DESKTOP_CONTROL?.trim().toLowerCase();
    return raw === "run" ? "run" : "direct";
  }
  const raw = process.env.CYPHER_DESKTOP_CONTROL?.trim().toLowerCase();
  if (!raw || !process.env.CYPHER_CHAT_ID) return undefined;
  return raw === "run" ? "run" : "direct";
}

function resolveDesktopImageWindow(sessionCtx?: SessionContextView): number | undefined {
  if (sessionCtx) {
    if (typeof sessionCtx.desktopImageWindow === "number") {
      return parseDesktopImageWindow(sessionCtx.desktopImageWindow);
    }
    return parseDesktopImageWindow(sessionCtx.env?.CYPHER_DESKTOP_IMAGE_WINDOW);
  }
  return parseDesktopImageWindow(process.env.CYPHER_DESKTOP_IMAGE_WINDOW);
}

export default function cypherDesktopTools(pi: ExtensionAPI): void {
  const sessionCtx = currentSessionCtx();
  const mode = resolveDesktopMode(sessionCtx);
  if (!mode) return;
  const defs = mode === "run" ? RUN_TOOLS : TOOLS;
  const descriptors = sessionCtx
    ? buildToolDescriptors(defs, createDesktopCaller(sessionCtx))
    : mode === "run"
      ? DESKTOP_RUN_TOOL_DESCRIPTORS
      : DESKTOP_TOOL_DESCRIPTORS;
  const offered = sessionCtx?.lockedTools
    ? descriptors.filter((tool) => sessionCtx.lockedTools!.includes(tool.name))
    : descriptors;
  registerPi(pi, offered);

  const imageWindow = resolveDesktopImageWindow(sessionCtx);
  if (imageWindow !== undefined && typeof (pi as { on?: unknown }).on === "function") {
    pi.on("context", (event: any) => {
      if (!Array.isArray(event?.messages)) return undefined;
      const pruned = pruneOldDesktopScreenshots(event.messages, imageWindow);
      return pruned === event.messages ? undefined : { messages: pruned };
    });
  }
}
