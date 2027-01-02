/**
 * The Antigravity runtime's driver (docs/design/antigravity.md): one per chat, the same JSONL
 * wire as the Claude driver (protocol/vectors/agent-events-v1.json + §4's additions), talking ACP
 * to the owner's UNMODIFIED `agy acp` (never patched, never its credentials, never a raw model:
 * agy keeps its own loop and tools; §0).
 *
 * - `start` spawns `agy acp [--sandbox]` with the per-chat env the plugin's gate needs
 *   (CYPHER_AGY_SOCKET, CYPHER_AGY_HOOK, CYPHER_AGY_NODE), opens/resumes/forks the session with
 *   Cypher's MCP bridge and the addendum, pins the mode to `default` and applies model + level.
 * - Every agy tool call is decided by Cypher's policy in the plugin's PreToolUse hook (the
 *   bridge asks this driver's socket); every `session/request_permission` is answered from the
 *   decision recorded for that toolCallId, and denied when there is none; a running tool_call
 *   with no record cancels the turn (§Q3 layers 1, 2, 4). Fail closed, whatever the hook did.
 * - `send` mid-turn is a steer (a second session/prompt); `interrupt` is session/cancel, then
 *   SIGTERM, then SIGKILL; `level` is set_config_option (a sandbox change restarts agy and
 *   resumes); `listModels`, `signIn`, `signOut` are the short-lived driver's frames.
 * - `peerRun: true` is refused before agy starts (§Q8: one person's entitlement, never others').
 */
import { spawn } from "node:child_process";
import type { ChildProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { createServer } from "node:net";
import type { Server, Socket } from "node:net";
import { homedir, tmpdir } from "node:os";
import { extname, join } from "node:path";
import { pathToFileURL } from "node:url";

import type { Permissions } from "../policy/core.ts";
import type { HostEntry } from "../policy/host.ts";
import { claudeAppend } from "../features/prompt-blocks.ts";
import { CODEMODE_TOOL, codemodeTool } from "../tools/codemode.ts";
import type { CodemodeApi } from "../tools/codemode.ts";
import { parseDesktopImageWindow, pruneOldDesktopScreenshots, pruneToolResultImages } from "../tools/desktop-image-pruning.ts";
import type { CommandReply } from "../tools/subagent.ts";
import type { CypherTool, ToolResult } from "../tools/tool.ts";
import { callToolResult, promptAddendum } from "../tools/sdk.ts";
import type { ChatModes, ModeReply } from "../claude-driver/chat-modes.ts";
import { ClaudeChatHost, dialogUi } from "../claude-driver/claude-host.ts";
import { ProcessGroups } from "../claude-driver/pgroups.ts";
import type { Question } from "../claude-driver/claude-host.ts";
import type { ChatTranslation } from "../claude-driver/translation.ts";
import { AcpClient, RpcError, isAuthError } from "./acp-client.ts";
import { McpHttpServer } from "./mcp-http.ts";
import type { McpHttpServerLike, McpHttpServerOptions, McpHttpTool } from "./mcp-http.ts";
import { AgyMapper } from "./mapper.ts";
import type { Line } from "./mapper.ts";
import { AGY_POINTERS, AgyPolicy, SUBAGENT_DENIAL, pointerText } from "./policy-host.ts";
import { AGY_COMMANDS, AGY_OFFERED_COMMANDS, commandsNote, refusedCommandText } from "./commands.ts";
import {
  AGY_CYPHER_PREFIX,
  AGY_LEGACY_CYPHER_PREFIX,
  AGY_PLUGIN_CYPHER_PREFIX,
  CYPHER_PLUGIN_SERVER,
  CYPHER_SERVER,
  agyDenyReason,
  agyInput,
  agyResolvedCall,
  agyToolDescription,
  cypherToolName,
} from "./tool-kinds.ts";

export const WIRE = { major: 1, minor: 1 };
export const DRIVER_VERSION = "0.1.0";
/** The agy versions this driver was tested with (R2): others start with a warning Notice. */
export const TESTED_AGY = ["1.5.25", "1.6.7"];
export const PLUGIN_NAME = "cypher-antigravity";
/**
 * The oldest installed plugin whose gate and MCP bridge this driver trusts (the bundle's
 * agy-plugin/plugin.json): 1.0.3 adds `mcp_config.json` (`timeoutSeconds: -1`, lifting agy's
 * 3-minute MCP cap) alongside 1.0.2's 24 h hook timeout.
 */
export const MIN_PLUGIN_VERSION = "1.0.3";
/** How long an interrupt waits for agy's cancelled reply before SIGTERM, then SIGKILL. */
export const CANCEL_WAIT_MS = 5000;
export const KILL_WAIT_MS = 2000;

/**
 * agy's own commands (1.5.25 `available_commands_update`, §Q6): one table (commands.ts
 * `AGY_COMMAND_TABLE`: offered / shared with Cypher's table / what Cypher has instead). Refused
 * when typed unless the start config's `nativeCommands` passes them; agy's later list is added
 * when it comes.
 */
export { AGY_COMMANDS, refusedCommandText } from "./commands.ts";

/**
 * Cypher ReasoningLevel → agy's `thought_level` (§Q5, updated for 1.5.31+ / 1.6.7).
 * When `offered` (the active model family's `thought_level` options from `configOptions`) is
 * supplied, picks strictly from `offered` so we never send an unoffered level and trigger
 * `thoughtLevelNotOfferedError`:
 * - `minimal` / `none` prefers `"none"` when offered, falling back to `"low"` / nearest offered;
 * - `max` / `ultra` / `ultracode` / `ultrathink` prefers `"max"` when offered, else `"xhigh"` / nearest offered;
 * - without `offered`, uses the 1.5.25-compatible defaults (`minimal -> low`, `max -> xhigh`).
 * Returns `undefined` when `reasoning` is unset so agy's server-default effort stands (1.5.31+).
 */
export function thoughtLevel(reasoning: string | null | undefined, offered?: readonly string[]): string | undefined {
  if (!reasoning) return undefined;
  const key = reasoning.toLowerCase();
  const allowed = Array.isArray(offered) && offered.length > 0 ? offered : undefined;
  if (!allowed) {
    const table: Record<string, string> = {
      none: "low",
      minimal: "low",
      low: "low",
      medium: "medium",
      high: "high",
      xhigh: "xhigh",
      max: "xhigh",
      ultra: "xhigh",
      ultracode: "xhigh",
      ultrathink: "xhigh",
    };
    return table[key] ?? "xhigh";
  }
  const preferences: Record<string, readonly string[]> = {
    none: ["none", "low", "medium", "high", "xhigh", "max"],
    minimal: ["none", "low", "medium", "high", "xhigh", "max"],
    low: ["low", "none", "medium", "high", "xhigh", "max"],
    medium: ["medium", "low", "high", "none", "xhigh", "max"],
    high: ["high", "medium", "xhigh", "max", "low", "none"],
    xhigh: ["xhigh", "high", "max", "medium", "low", "none"],
    max: ["max", "xhigh", "high", "medium", "low", "none"],
    ultra: ["max", "xhigh", "high", "medium", "low", "none"],
    ultracode: ["max", "xhigh", "high", "medium", "low", "none"],
    ultrathink: ["max", "xhigh", "high", "medium", "low", "none"],
  };
  const order = preferences[key] ?? preferences.xhigh!;
  for (const candidate of order) {
    if (allowed.includes(candidate)) return candidate;
  }
  return allowed[0];
}

export type StartConfig = {
  cwd: string;
  model?: string | null;
  reasoning?: string | null;
  sandbox?: string | null;
  resume?: string | null;
  forkFrom?: string | null;
  /** Per-turn fork point (`messageId`, e.g. `"step-5"`, agy 1.5.28+ `_meta.jetbrains.air.fork`). */
  forkAt?: string | null;
  persistSession?: boolean | null;
  appendSystemPrompt?: string | null;
  mcpServers?: Record<string, any> | null;
  botToolsModule?: string | null;
  memoryToolsModule?: string | null;
  desktopToolsModule?: string | null;
  /** Computer Use tool exposure mode (`"direct"` or `"run"`), omitted when inactive. */
  desktopMode?: "direct" | "run" | null;
  /** Sliding-window screenshot retention limit for dedicated desktop sub-runs. */
  desktopImageWindow?: number | null;
  chatRenderingModule?: string | null;
  explainModule?: string | null;
  judgeModel?: string | null;
  agyPath?: string | null;
  peerRun?: boolean | null;
  nativeCommands?: string[] | null;
  /** The run's tool list in Pi's names (a child's profile, a workspace thread's list; Pi's `--tools`): agy is held to it. */
  tools?: string[] | null;
};

export interface DriverDeps {
  write(frame: object): void;
  /** Start agy (`agyPath acp …`); tests pass a fake. */
  spawnAgy?(path: string, args: string[], env: NodeJS.ProcessEnv, cwd: string): ChildProcess;
  /** The Cypher tools offered through the MCP bridge (runtimes.md §6 minus the file and shell tools). */
  tools?(config: StartConfig, driver: Driver): Promise<CypherTool<any, any>[]>;
  /** Extra Cypher tools callable ONLY inside `codemode` scripts (never exposed in top-level MCP `tools/list`). */
  codemodeTools?(config: StartConfig, driver: Driver): Promise<CypherTool<any, any>[]> | CypherTool<any, any>[];
  permissions(config: StartConfig): Permissions;
  complete?: (system: string, prompt: string, signal: AbortSignal) => Promise<string | undefined>;
  /** Absolute paths the plugin's gate and agy's MCP config need (in the Runtime bundle). */
  node: string;
  hookBridge: string;
  mcpBridge: string;
  /** Where agy installs plugins (`~/.gemini/config/plugins`); the driver reads only its own plugin's manifest there. */
  pluginsDir?: string;
  mint?: () => string;
  agentDir?: string;
  chatId?: string;
  /** Per-chat sidecar JSONL (`CYPHER_AGY_SIDECAR_FILE`, set by Rust per persistent chat). */
  sidecarFile?: string;
  /** App-shipped prompt blocks, project context files, `/explain`, `/scripts` (claude-driver/chat-modes.ts). */
  modes?: ChatModes;
  /** QuickJS sandbox library for Cypher's `codemode` tool (`@earendil-works/pi-codemode`). */
  codemode?: CodemodeApi;
  /** Called once after the chat's first prompt is sent (recovers durable background subagent outbox). */
  started?(driver: Driver): void;
  /** Delegation section appended to the system prompt at session start (agy-driver/subagents.ts). */
  promptSection?(driver: Driver): string | undefined;
  /** Mid-session `<system-reminder>` notes (orchestrate / explain / scripts toggles) prepended to the next prompt. */
  note?(driver: Driver): string | undefined;
  /** Driver-handled slash commands (`/orchestrate`, `/subagents`, `/subagent-status`, `/subagent-retry`). */
  command?(name: string, args: string, driver: Driver): CommandReply | undefined;
  /** Chat translation (claude-driver/translation.ts), built on start for persistent chats. */
  translation?(driver: Driver): Promise<ChatTranslation | undefined> | ChatTranslation | undefined;
  /** Cleanup hook when the driver closes (shuts down subagent router). */
  closed?(driver: Driver): void;
  exit?(code: number): void;
  /** Every ACP frame (tests). */
  acpFrame?(frame: any, direction: "in" | "out"): void;
  /** One line per policy step (start state, every hook decision, every permission request, a call that ran undecided); stderr when left out. */
  log?(line: string): void;
  /** Tests shorten the interrupt's waits. */
  cancelWaitMs?: number;
  killWaitMs?: number;
  /** Where agy keeps each conversation's artifacts (`~/.gemini/antigravity-cli/brain`; tests pass their own). */
  artifactRoot?: string;
  /** The chat's process-group record for Cypher's bash (CYPHER_AGY_PID_FILE, set by Rust per chat). */
  pidFile?: string;
  /** A child run's subagent profile (PI_SUBAGENT_AGENT), named in the reason a call outside it is denied with. */
  agent?: string;
  /** Force legacy stdio `mcp-bridge.mjs` instead of the in-process HTTP MCP server (default: env `CYPHER_AGY_MCP_STDIO`). */
  mcpStdio?: boolean;
  /** Test seam: override construction of the loopback HTTP MCP server (e.g., simulate bind failure). */
  createMcpHttp?: (options: McpHttpServerOptions) => McpHttpServerLike;
}

/** agy's artifact folders, one per conversation (generate_image and agy's plans land there; probe 2026-12-11). */
export const AGY_ARTIFACT_ROOT = join(homedir(), ".gemini", "antigravity-cli", "brain");

/**
 * High-frequency core Cypher tools kept eager on `agy 1.5.26+` via `_meta["antigravity/alwaysLoad"]: true`.
 * Lower-frequency Workspace / Bot tools (30+ descriptors) and history tools omit `alwaysLoad` so `agy`
 * lazy-loads them via `call_mcp_tool`, keeping prompt token usage well under the 20k customization budget.
 * Active Computer Use tools (`desktop_*`) are also eager when enabled for the chat.
 */
export const AGY_EAGER_CYPHER_TOOLS: ReadonlySet<string> = new Set([
  "bash",
  "wait",
  "request_permission",
  CODEMODE_TOOL,
  "subagent",
  "send_message",
  "reply_message",
  "read_inbox",
  "memory",
  "goal_complete",
  "goal_blocked",
  "goal_wait",
]);

/** Whether a Cypher MCP tool should advertise `_meta: { "antigravity/alwaysLoad": true }` on `agy 1.5.26+`. */
export function isEagerCypherTool(name: string): boolean {
  return AGY_EAGER_CYPHER_TOOLS.has(name) || name.startsWith("desktop_");
}

export const AGY_ALWAYS_LOAD_META: Readonly<Record<string, boolean>> = { "antigravity/alwaysLoad": true };

/**
 * The prompt line that names Cypher's tools for agy's turned-off ones (policy-host.ts
 * AGY_POINTERS), so the model does not spend a denied call finding out. Names only tools offered.
 */
export function toolSplitNote(offered: readonly string[], prefix: string = AGY_CYPHER_PREFIX): string {
  const has = (name: string) => offered.includes(name);
  const tool = (name: string) => `${prefix}${name}`;
  const parts = [
    has("bash") ? `run shell commands with ${tool("bash")} (Antigravity's run_command and manage_task are turned off; for a background job use \`&\` and \`kill\`)` : "",
    has("wait") ? `wait for long-running commands, background jobs, CI, or external conditions with ${tool("wait")} instead of polling in a loop` : "",
    has("subagent") ? `delegate with ${tool("subagent")}, not Antigravity's subagents, swarm or run_workflow` : "",
    has("request_permission") ? `ask for file access with ${tool("request_permission")}` : "",
    has(CODEMODE_TOOL) ? `batch or filter multiple tool calls in one JS script with ${tool(CODEMODE_TOOL)} (including \`read\`, \`ls\`, \`grep\`, \`find\`, \`bash\`, and other Cypher tools when offered)` : "",
    offered.some((name) => /memory|history/.test(name)) ? `memory and past conversations are Cypher's tools (${offered.filter((name) => /memory|history/.test(name)).map(tool).join(", ")})` : "",
  ].filter(Boolean);
  // The same words as the schedule deny reason (policy-host.ts AGY_POINTERS.schedule): routines, never goal tools.
  return `In Cypher: ${parts.join("; ")}. ${pointerText(AGY_POINTERS.schedule, offered)}`;
}

/** Ahead of the first prompt after the owner's Stop: agy keeps the stopped prompt in its history, unanswered. */
export const STOPPED_NOTE =
  "(Cypher: the user stopped your previous reply. That request is cancelled: do not continue, finish or answer it unless the message below asks for it again. Answer only the message below.)";

/** Appended ONLY for Antigravity DesktopSubRunner runs so the model reads MCP screenshots saved to `.system_generated/steps/`. */
export const AGY_DESKTOP_SUBRUNNER_MEDIA_NOTE =
  "Note: Antigravity saves MCP screenshot images from desktop_windows, desktop_screenshot, and desktop_act to .system_generated/steps/<N>/media_*; call read_file on that saved path whenever you need to visually inspect the screen or verify your actions.";

/** Why an agy chat does not start where Cypher's policy cannot enforce (permission control off, or no sandbox). */
export const UNENFORCED =
  "Antigravity chats need Cypher's permission control, which is off or cannot sandbox on this device: Cypher decides every Antigravity tool call. Turn it on in Settings → Permissions.";

/** UNENFORCED, and when the host can't sandbox, why and where the fix is (policy/sandbox-host.ts). */
export function unenforced(problem?: { why?: string; command?: string }): string {
  if (!problem?.why) return UNENFORCED;
  const fix = problem.command ? " Settings → Permissions shows the one command that fixes it." : "";
  return `Antigravity chats need Cypher's permission control, which cannot sandbox on this device: ${problem.why}${fix}`;
}

/** A newer-or-equal dotted version. */
export function versionAtLeast(have: string, want: string): boolean {
  const a = have.split(".").map((part) => Number.parseInt(part, 10) || 0);
  const b = want.split(".").map((part) => Number.parseInt(part, 10) || 0);
  for (let i = 0; i < Math.max(a.length, b.length); i++) if ((a[i] ?? 0) !== (b[i] ?? 0)) return (a[i] ?? 0) > (b[i] ?? 0);
  return true;
}

/** agy's hook timeout when the installed plugin's hooks.json does not say (plugin 1.0.1's value), in seconds. */
export const DEFAULT_HOOK_TIMEOUT_S = 600;

/**
 * How long one hook may take, from the installed plugin's own hooks.json (agy kills a hook after its
 * `timeout`, in seconds, and then falls back to its own policy): the bridge answers `deny` a little
 * before that (`bridgeMs`), and the owner's question is withdrawn a little before the bridge
 * (`ownerMs`), so a timeout is always Cypher's deny, never agy's fail-open (N2).
 */
export function hookBudget(pluginsDir: string): { timeoutS: number; bridgeMs: number; ownerMs: number } {
  let timeoutS = DEFAULT_HOOK_TIMEOUT_S;
  try {
    const hooks = JSON.parse(readFileSync(join(pluginsDir, PLUGIN_NAME, "hooks.json"), "utf8"));
    const found = Object.values(hooks ?? {})
      .flatMap((group: any) => (Array.isArray(group?.PreToolUse) ? group.PreToolUse : []))
      .flatMap((entry: any) => (Array.isArray(entry?.hooks) ? entry.hooks : []))
      .map((hook: any) => Number(hook?.timeout))
      .filter((value: number) => Number.isFinite(value) && value > 0);
    if (found.length) timeoutS = Math.min(...found);
  } catch {
    // No hooks.json (or unreadable): agy's own value for plugin 1.0.1.
  }
  const ms = timeoutS * 1000;
  return { timeoutS, bridgeMs: Math.max(1, ms - Math.min(5_000, ms * 0.05)), ownerMs: Math.max(1, ms - Math.min(10_000, ms * 0.1)) };
}

/** Whether the installed Cypher plugin ships `mcp_config.json` (1.0.3+, lifting the 3-minute MCP cap). */
export function hasPluginMcp(pluginsDir: string): boolean {
  return existsSync(join(pluginsDir, PLUGIN_NAME, "mcp_config.json"));
}

/** The installed Cypher plugin's state: ours to read (§Q2), never agy's credentials. */
export function pluginState(pluginsDir: string): { state: "ok" } | { state: "missing" | "stale"; want: string } {
  const manifest = join(pluginsDir, PLUGIN_NAME, "plugin.json");
  if (!existsSync(manifest)) return { state: "missing", want: MIN_PLUGIN_VERSION };
  try {
    const version = String(JSON.parse(readFileSync(manifest, "utf8")).version ?? "0");
    return versionAtLeast(version, MIN_PLUGIN_VERSION) ? { state: "ok" } : { state: "stale", want: MIN_PLUGIN_VERSION };
  } catch {
    return { state: "stale", want: MIN_PLUGIN_VERSION };
  }
}

/** The chat's MCP servers (Claude's record form) in ACP's array form (env as [{name, value}]). */
export function acpServers(servers: Record<string, any>): any[] {
  return Object.entries(servers).map(([name, spec]) => {
    const type = spec?.type ?? (spec?.url ? "http" : "stdio");
    if (type === "http" || type === "sse") {
      const headers = Object.entries(spec.headers ?? {}).map(([key, value]) => ({ name: key, value: String(value) }));
      return { type, name, url: spec.url, headers };
    }
    const env = Object.entries(spec?.env ?? {}).map(([key, value]) => ({ name: key, value: String(value) }));
    return { name, command: spec?.command ?? "", args: Array.isArray(spec?.args) ? spec.args : [], env };
  });
}

/** agy 1.6.7 `inlineMedia` / `promptToUserMessage` decoded byte caps (exceeding either returns -32602). */
export const MAX_INLINE_MEDIA_FILE_BYTES = 20 * 1024 * 1024;
export const MAX_INLINE_MEDIA_TOTAL_BYTES = 30 * 1024 * 1024;

const IMAGE_TYPES: Record<string, string> = {
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".gif": "image/gif",
  ".webp": "image/webp",
  ".bmp": "image/bmp",
  ".tif": "image/tiff",
  ".tiff": "image/tiff",
};
/** HEIC/HEIF image support added in agy 1.6.5. */
const HEIF_IMAGE_TYPES: Record<string, string> = {
  ".heic": "image/heic",
  ".heif": "image/heif",
};
/** Native `AudioContentBlock` formats supported in agy 1.5.27+ (`promptCapabilities.audio`). */
const AUDIO_TYPES: Record<string, string> = {
  ".mp3": "audio/mpeg",
  ".wav": "audio/wav",
  ".m4a": "audio/mp4",
  ".aac": "audio/aac",
  ".ogg": "audio/ogg",
  ".opus": "audio/opus",
  ".flac": "audio/flac",
};
/** Native `EmbeddedResourceContentBlock` (`type: "resource"`, blob) media supported in agy 1.5.27+. */
const RESOURCE_MEDIA_TYPES: Record<string, string> = {
  ".pdf": "application/pdf",
  ".mp4": "video/mp4",
  ".mov": "video/quicktime",
  ".webm": "video/webm",
  ".m4v": "video/x-m4v",
  ".3gp": "video/3gpp",
  ".mkv": "video/x-matroska",
  ".avi": "video/x-msvideo",
  ".mpeg": "video/mpeg",
  ".mpg": "video/mpeg",
};

/**
 * The chat's model as Pi's tool factories read it from their context (`ctx.model`): Pi's `read`
 * checks `model.input.includes("image")` on every call and `bash` exports `PI_PROVIDER`/`PI_MODEL`.
 * Every Antigravity model takes text and images.
 */
export function piToolModel(id: string): { provider: string; id: string; input: string[] } {
  return { provider: "antigravity", id, input: ["text", "image"] };
}
/** The permission kinds the proto and every shipped client accept (cypher_proto::PermissionPromptKind); file asks are `access`. */
export const PERMISSION_KINDS: Record<string, string> = { escalate: "escalate", access: "access", network: "network", tool: "tool", read: "access", write: "access" };

const COMMAND = /^\/([A-Za-z0-9][\w:.-]*)(?:\s+([\s\S]*))?$/;

type HookRecord = { name: string; args: string; used: boolean };

export class Driver {
  readonly deps: DriverDeps;
  config: StartConfig | undefined;
  mapper: AgyMapper | undefined;
  policy: AgyPolicy | undefined;
  chatHost: ClaudeChatHost | undefined;
  conversation: HostEntry[] = [];
  acp: AcpClient | undefined;
  private child: ChildProcess | undefined;
  private server: Server | undefined;
  private runDir: string | undefined;
  socketPath: string | undefined;
  /** In-process loopback Streamable HTTP MCP server (undefined when using plugin MCP or legacy stdio `mcp-bridge.mjs`). */
  mcpHttp: McpHttpServerLike | undefined;
  private usePluginMcp = false;
  private useStdioMcp = false;
  /** Session ids this driver created or resumed: the hook's conversationId must be one of them. */
  private sessions = new Set<string>();
  private sessionId: string | undefined;
  private initResult: any;
  private permissionsMade: Permissions | undefined;
  private permissionsReady = false;
  private tools: CypherTool<any, any>[] = [];
  private hookCalls = new Map<string, HookRecord>();
  /** Calls Cypher allowed (the hook's auto_approve, or a request_permission answered allow): the only ones that may complete (§Q3 layer 4). */
  private allowedCalls = new Set<string>();
  /**
   * Cypher tool calls running for agy (by tool call id). agy may give up on one while it runs — it cuts
   * every MCP call at 3 minutes (tool-kinds.ts AGY_MCP_CALL_CAP_MS; ACP has no timeout to pass) — and the call is then
   * abandoned: its handler is aborted (a sync subagent's child is cancelled, a command is stopped).
   * Abandoned means: agy sent MCP's notifications/cancelled, the MCP bridge's connection closed,
   * agy marked the call failed while it ran, the turn ended, or the owner interrupted.
   */
  private runningCalls = new Map<string, AbortController>();
  /** agy's model ids → the names its model list gives them (session/new's configOptions), for the card. */
  private modelNames = new Map<string, string>();
  /** The `thought_level` values currently offered for the active model family (from `configOptions`). */
  private offeredThoughtLevels: string[] = [];
  /** The session's model when the start config names none (agy's current one). */
  private sessionModel: string | undefined;
  /** The owner stopped a turn: the next prompt tells agy not to go back to it (STOPPED_NOTE). */
  private stoppedByOwner = false;
  private budget: ReturnType<typeof hookBudget> | undefined;
  private asks = new Map<string, { resolve: (labels: string[] | undefined) => void }>();
  private askSeq = 0;
  /** Hook connections waiting for a decision: each is told when an owner card opens or none is left (hook-watchdog.mjs). */
  private hookSockets = new Set<Socket>();
  private ownerPending = false;
  private agyCommands = new Set<string>(AGY_COMMANDS);
  /** Engine `send` frames this run took (the first is the run's own prompt; the rest are ledgered steers). */
  private sends = 0;
  private log = (line: string): void => (this.deps.log ? this.deps.log(line) : void process.stderr.write(`agy-driver: ${line}\n`));
  /** Diagnostics, default off (main.mjs `CYPHER_AGY_DRIVER_LOG`): each step of a Cypher tool call and what it awaits. */
  private tracing = Boolean(process.env.CYPHER_AGY_DRIVER_LOG);
  private trace = (line: string): void => {
    if (this.tracing) this.log(`trace: ${line}`);
  };
  /** An object whose method calls (and their promises' outcome) are traced, when tracing. */
  private traced<T extends object>(label: string, target: T): T {
    if (!this.tracing) return target;
    return new Proxy(target, {
      get: (object, key, receiver) => {
        const value = Reflect.get(object, key, receiver);
        // A request host's dialogs (`ui.select`, the owner's question) are traced too.
        if (key === "ui" && value && typeof value === "object") return this.traced(`${label}.ui`, value);
        if (typeof value !== "function") return value;
        return (...args: unknown[]) => {
          this.trace(`${label}.${String(key)} →`);
          const out = value.apply(object, args);
          if (out && typeof (out as Promise<unknown>).then === "function") {
            (out as Promise<unknown>).then(
              () => this.trace(`${label}.${String(key)} ← settled`),
              (error) => this.trace(`${label}.${String(key)} ← rejected ${String(error?.message ?? error)}`),
            );
          } else this.trace(`${label}.${String(key)} ← returned`);
          return out;
        };
      },
    });
  }
  private ownerServers: string[] = [];
  private closing = false;
  private desktopImageWindow: number | undefined;
  /** agy was stopped (interrupt fallback, exit, a sandbox change): the next send starts it again and resumes. */
  private needsRestart = false;
  private interruptTimer: ReturnType<typeof setTimeout> | undefined;
  private broken: string | undefined;
  private assistantText = "";
  private assistantCalls: any[] = [];
  /** Current assistant text since the last tool call / turn boundary, for step & final translation. */
  private stepText = "";
  private translation: ChatTranslation | undefined;
  private outboxRecovered = false;
  private stops = 0;
  /** Cypher's bash runs each command in its own recorded process group (as on Claude, runtimes.md §6.3). */
  private groupsMade: ProcessGroups | undefined;
  /** Active background-activity sources (e.g. `subagents`, `delivery`); transitions emit `backgroundActivity`. */
  private backgroundSources = new Set<string>();
  private backgroundActivityActive = false;

  constructor(deps: DriverDeps) {
    this.deps = deps;
  }

  private get groups(): ProcessGroups {
    this.groupsMade ??= new ProcessGroups({
      pidFile: this.deps.pidFile || process.env.CYPHER_AGY_PID_FILE || join(tmpdir(), `cypher-agy-${process.pid}.pids.jsonl`),
      ...(this.deps.chatId ? { chatId: this.deps.chatId } : {}),
      onReaped: (groups) => this.deps.write({ type: "reaped", groups }),
    });
    return this.groupsMade;
  }

  /** The current conversation's artifact folder: agy's own scratch, writable like the workspace. */
  artifactDir(): string | undefined {
    return this.sessionId ? join(this.deps.artifactRoot ?? AGY_ARTIFACT_ROOT, this.sessionId) : undefined;
  }

  /** A session of this chat: the hook answers for it, and its artifact folder is the chat's scratch. */
  private ownSession(sessionId: string): void {
    this.sessions.add(sessionId);
    const dir = join(this.deps.artifactRoot ?? AGY_ARTIFACT_ROOT, sessionId);
    (this.permissions() as Partial<Permissions>).addScratch?.(dir);
  }

  ready(): void {
    this.deps.write({ type: "ready", wire: WIRE, driver: DRIVER_VERSION, runtime: "agy" });
  }

  /**
   * Track a named background-activity source (pending background subagent runs/outbox or an
   * in-flight background delivery turn) and emit `{ type: "backgroundActivity", active }` only
   * on idle ↔ active transitions so Layer 1's warm-pool reaper exempts this session until settled.
   */
  setBackgroundActivity(source: string, active: boolean): void {
    if (active) this.backgroundSources.add(source);
    else this.backgroundSources.delete(source);
    this.syncBackgroundActivity();
  }

  get hasBackgroundActivity(): boolean {
    return this.backgroundActivityActive;
  }

  private syncBackgroundActivity(): void {
    const next = !this.closing && this.backgroundSources.size > 0;
    if (next === this.backgroundActivityActive) return;
    this.backgroundActivityActive = next;
    this.deps.write({ type: "backgroundActivity", active: next });
  }

  private emit(lines: Line[]): void {
    for (const line of lines) {
      this.completeMessage(line);
      this.note(line);
      this.deps.write(line);
    }
  }

  /** The judge's conversation from the driver's own record: the owner's texts, the assistant's words and calls. */
  private note(line: Line): void {
    const body = (line as any).event;
    if (!body) return;
    if (body.type === "textDelta") {
      this.assistantText += body.text;
      this.stepText += body.text;
    } else if (body.type === "toolCall") {
      if (this.translation && this.stepText.trim()) {
        const text = this.stepText;
        this.stepText = "";
        void this.translation.assistant({
          message: {
            content: [
              { type: "text", text },
              { type: "tool_use", id: body.id, name: body.call?.name ?? body.call?.kind ?? "tool", input: body.call ?? {} },
            ],
          },
        });
      } else {
        this.stepText = "";
      }
      this.assistantCalls.push({ type: "toolCall", id: body.id, name: body.call?.name ?? body.call?.kind, arguments: body.call });
    } else if (body.type === "done" || body.type === "steered") {
      this.stepText = "";
      this.flushAssistant();
    }
  }

  /**
   * Before the line that ends an answer (`done`, `steered`), when it said or called anything: the message's
   * model, its id and the display name agy's own model list gives it ("Gemini 4 Hydrogen"), as the Claude
   * driver's `assistantMessageCompleted` carries it. The engine records it for the message strip (round 7 A12).
   */
  private completeMessage(line: Line): void {
    const type = (line as any).event?.type;
    if (type !== "done" && type !== "steered") return;
    const harnessMessageId = this.mapper?.takeAgyMessageId();
    if (!this.assistantText && this.assistantCalls.length === 0) return;
    const id = this.config?.model || this.sessionModel;
    if (!id && !harnessMessageId) return;
    const label = id ? this.modelNames.get(id) : undefined;
    const event = {
      type: "assistantMessageCompleted",
      assistantMessageId: (this.deps.mint ?? (() => randomUUID()))(),
      ...(id ? { model: { model: id, ...(label ? { label } : {}) } } : {}),
      ...(harnessMessageId ? { harnessMessageId } : {}),
    };
    this.deps.write({ type: "event", event } as Line);
  }

  private flushAssistant(): void {
    const parts = [...(this.assistantText ? [{ type: "text", text: this.assistantText }] : []), ...this.assistantCalls];
    if (parts.length) this.conversation.push({ type: "message", message: { role: "assistant", content: parts } });
    this.assistantText = "";
    this.assistantCalls = [];
  }

  async handle(frame: any): Promise<void> {
    switch (frame?.type) {
      case "start":
        return this.start(frame.config ?? {});
      case "send":
        return this.send(frame);
      case "interrupt":
        return this.interrupt();
      case "answer":
        return this.answer(frame.requestId, Array.isArray(frame.answers) ? frame.answers : []);
      case "level":
        return this.level(frame);
      case "close":
        return this.close();
      case "listModels":
        return this.listModels(frame);
      case "signIn":
        return this.signIn(frame);
      case "signOut":
        return this.signOut(frame);
      default:
        process.stderr.write(`agy-driver: unknown control frame ${JSON.stringify(frame?.type)}\n`);
    }
  }

  permissions(): Permissions {
    if (!this.permissionsReady) {
      this.permissionsReady = true;
      this.permissionsMade ??= this.deps.permissions(this.config!);
      this.permissionsMade.useHost(this.chatHost!);
      this.permissionsMade.reload(this.config!.cwd, this.chatHost!.transcript() as never);
    }
    return this.permissionsMade;
  }

  // --- Owner questions ----------------------------------------------------------------------

  ask = (question: Question, toolUseId: string | null, signal: AbortSignal | undefined): Promise<string[] | undefined> => {
    const requestId = `ask-${++this.askSeq}`;
    return new Promise((resolve) => {
      if (signal?.aborted) return resolve(undefined);
      const onAbort = () => {
        if (!this.asks.delete(requestId)) return;
        this.ownerChanged();
        this.deps.write({ type: "askWithdrawn", requestId });
        resolve(undefined);
      };
      signal?.addEventListener("abort", onAbort, { once: true });
      this.asks.set(requestId, {
        resolve: (labels) => {
          signal?.removeEventListener("abort", onAbort);
          resolve(labels);
        },
      });
      this.ownerChanged();
      const permission = question.permission ? { ...question.permission, kind: PERMISSION_KINDS[question.permission.kind] ?? "tool" } : undefined;
      this.deps.write({ type: "policyAsk", requestId, toolUseId, questions: [{ ...question, id: requestId, ...(permission ? { permission } : {}) }] });
    });
  };

  private answer(requestId: string, answers: { labels?: string[] }[]): void {
    const pending = this.asks.get(requestId);
    if (!pending) return;
    this.asks.delete(requestId);
    this.ownerChanged();
    const labels = answers.flatMap((answer) => answer.labels ?? []);
    pending.resolve(labels.length ? labels : undefined);
  }

  private withdrawAll(): void {
    this.policy?.withdrawAll();
    for (const [requestId, pending] of [...this.asks]) {
      this.asks.delete(requestId);
      this.deps.write({ type: "askWithdrawn", requestId });
      pending.resolve(undefined);
    }
    this.ownerChanged();
  }

  /** Whether an owner card is pending, told to every waiting hook when it changes (the bridge's stall clock stops meanwhile). */
  private ownerChanged(): void {
    const pending = this.asks.size > 0;
    if (pending === this.ownerPending) return;
    this.ownerPending = pending;
    for (const socket of this.hookSockets) if (socket.writable) socket.write(`${JSON.stringify({ type: "owner", pending })}\n`);
  }

  // --- Start ----------------------------------------------------------------------------------

  private failStart(message: string): void {
    this.emit(new AgyMapper({ mint: () => randomUUID() }).fail(message));
  }

  async start(config: StartConfig): Promise<void> {
    if (this.config) return;
    // §Q8: a run answering anyone but the owner never reaches agy (one person's entitlement).
    if (config.peerRun) return this.failStart("Antigravity answers only its owner: a peer's question never runs on it.");
    if (config.mcpServers && (CYPHER_SERVER in config.mcpServers || CYPHER_PLUGIN_SERVER in config.mcpServers)) {
      return this.failStart("An MCP server in Settings is named `cypher` (or `cypher-antigravity_cypher`), which Cypher's own tools use. Rename it to start an Antigravity chat.");
    }
    const plugin = pluginState(this.pluginsDir);
    if (plugin.state !== "ok") {
      this.deps.write({ type: "plugin", state: plugin.state, want: plugin.want });
      return;
    }
    // Cypher decides every agy call (§Q3), so a chat whose policy cannot enforce on this device never
    // starts agy: with permission control off (Settings → Permissions) or no sandbox here
    // (`Permissions.status`), the library approves everything and the hook would approve every call
    // unchecked, agy's own asks included (step 3a's live check: no ask at all, read-only ignored).
    const made = this.deps.permissions(config);
    const available = made.status?.available === true;
    this.log(`policy: start chat=${this.deps.chatId ?? "-"} level=${made.level ?? "?"} enforcing=${made.enforcing === true} floorOnly=${made.floorOnly === true} available=${available}`);
    if (!available) return this.failStart(unenforced(made.status?.problem));
    this.permissionsMade = made;
    this.config = config;
    this.desktopImageWindow = parseDesktopImageWindow(
      config.desktopImageWindow ?? process.env.CYPHER_DESKTOP_IMAGE_WINDOW,
    );
    this.useStdioMcp = this.deps.mcpStdio ?? envBool(process.env.CYPHER_AGY_MCP_STDIO);
    const forceLegacyMcp = this.deps.mcpStdio !== undefined || Boolean(this.deps.createMcpHttp) || envBool(process.env.CYPHER_AGY_MCP_STDIO);
    this.usePluginMcp = !forceLegacyMcp && hasPluginMcp(this.pluginsDir);
    this.ownerServers = Object.keys(config.mcpServers ?? {});
    this.chatHost = new ClaudeChatHost(() => this.conversation);
    if (config.persistSession !== false && this.deps.sidecarFile) {
      this.chatHost.attach(this.deps.sidecarFile);
    }
    this.policy = new AgyPolicy({
      cwd: config.cwd,
      permissions: () => this.permissions(),
      ask: this.ask,
      notify: (text, level) => this.deps.write({ type: "event", event: { type: "notice", level, text } }),
      branch: () => this.conversation,
      complete: this.deps.complete,
      abort: () => void this.interrupt(),
      servers: this.ownerServers,
      artifactDir: () => this.artifactDir(),
      ...(Array.isArray(config.tools) ? { only: config.tools } : {}),
      cypherTools: () => this.tools.map((tool) => tool.name),
      // The card's "Requested by": Antigravity (AgyPolicy) and the chat's model, by the name agy's
      // own model list gives it ("Gemini 4 Hydrogen", as the picker says), not its id (audit A12).
      model: () => {
        const id = this.config?.model || this.sessionModel;
        return id ? (this.modelNames.get(id) ?? id) : undefined;
      },
      ...(this.deps.agent ? { agent: this.deps.agent } : {}),
    });
    this.mapper = new AgyMapper({ mint: this.deps.mint ?? (() => randomUUID()), servers: this.ownerServers, permissionOf: (id) => this.policy!.permissionOf(id) as never });
    try {
      await this.deps.modes?.load(config);
    } catch (error) {
      process.stderr.write(`agy-driver: the app's prompt files could not be loaded: ${String(error)}\n`);
    }
    if (config.persistSession !== false) {
      try {
        this.translation = await this.deps.translation?.(this);
      } catch (error) {
        process.stderr.write(`agy-driver: translation is off for this chat: ${String(error)}\n`);
      }
    }
    try {
      const tools = (await this.deps.tools?.(config, this)) ?? [];
      // A run held to a list (a child's profile, a workspace thread's tools: Pi's `--tools`) is
      // offered only the Cypher tools it names; the hook denies the rest too (policy-host.ts `agyProfileAllows`).
      const filtered = Array.isArray(config.tools) ? tools.filter((tool) => config.tools!.includes(tool.name)) : [...tools];
      const scripts = Boolean(this.deps.codemode && (!Array.isArray(config.tools) || config.tools.includes(CODEMODE_TOOL)));
      if (scripts) {
        const extra = (await this.deps.codemodeTools?.(config, this)) ?? [];
        const seen = new Set(filtered.map((tool) => tool.name));
        const extraFiltered = extra.filter((tool) => {
          if (Array.isArray(config.tools) && !config.tools.includes(tool.name)) return false;
          if (seen.has(tool.name)) return false;
          seen.add(tool.name);
          return true;
        });
        filtered.push(this.codemodeTool(this.deps.codemode!, [...filtered, ...extraFiltered]));
      }
      this.deps.modes?.scriptsOffered(scripts);
      this.tools = filtered;
    } catch (error) {
      return this.failStart(`Cypher's tools could not be set up: ${error instanceof Error ? error.message : String(error)}`);
    }
    try {
      await this.listen();
    } catch (error) {
      return this.failStart(`Cypher's permission bridge could not start: ${String(error)}`);
    }
    await this.open({
      resume: config.resume ?? undefined,
      forkFrom: config.forkFrom ?? undefined,
      forkAt: config.forkAt ?? undefined,
    });
  }

  private get pluginsDir(): string {
    return this.deps.pluginsDir ?? process.env.CYPHER_AGY_PLUGINS_DIR ?? join(homedir(), ".gemini", "config", "plugins");
  }

  /** Spawn agy for this chat (or a short-lived check) and initialize ACP. */
  private async launch(options: { chat: boolean }): Promise<any> {
    const config = this.config;
    // Rust's detection: the start config's (or a probe frame's) `agyPath`, else CYPHER_AGY_PATH.
    const path = config?.agyPath || process.env.CYPHER_AGY_PATH || "agy";
    const args = ["acp", ...(options.chat && config?.sandbox && config.sandbox !== "full-access" && config.sandbox !== "danger-full-access" ? ["--sandbox"] : [])];
    const env: NodeJS.ProcessEnv = { ...process.env };
    // The gate and plugin MCP bridge are inert without these (agy-plugin/scripts/{gate,mcp}.sh): a check never carries them.
    for (const key of ["CYPHER_AGY_SOCKET", "CYPHER_AGY_HOOK", "CYPHER_AGY_MCP_BRIDGE", "CYPHER_AGY_NODE"]) delete env[key];
    if (options.chat) {
      this.budget = hookBudget(this.pluginsDir);
      Object.assign(env, {
        CYPHER_AGY_SOCKET: this.socketPath,
        CYPHER_AGY_HOOK: this.deps.hookBridge,
        CYPHER_AGY_MCP_BRIDGE: this.deps.mcpBridge,
        CYPHER_AGY_NODE: this.deps.node,
        CYPHER_AGY_HOOK_TIMEOUT_MS: String(Math.round(this.budget.bridgeMs)),
      });
    }
    const cwd = config?.cwd ?? process.cwd();
    const child = this.deps.spawnAgy ? this.deps.spawnAgy(path, args, env, cwd) : spawn(path, args, { env, cwd, stdio: ["pipe", "pipe", "pipe"] });
    this.child = child;
    child.stderr?.on("data", (chunk) => process.stderr.write(chunk));
    const spawned = new Promise<void>((resolve, reject) => {
      child.once("spawn", resolve);
      child.once("error", reject);
    });
    const acp = new AcpClient(child.stdout!, child.stdin!, {
      request: (method, params) => this.agyRequest(method, params),
      notification: (method, params) => this.agyNotification(method, params),
      frame: this.deps.acpFrame,
    });
    this.acp = acp;
    child.once("exit", (code, signal) => this.agyExited(child, code, signal));
    await spawned;
    const init = await acp.request("initialize", {
      protocolVersion: 1,
      clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false, elicitation: { form: {} } },
      clientInfo: { name: "cypher-agy-driver", version: DRIVER_VERSION },
    });
    if (init?.protocolVersion !== 1) throw new Error(`Antigravity speaks ACP ${String(init?.protocolVersion)}; Cypher speaks ACP 1.`);
    this.initResult = init;
    return init;
  }

  /** Open the chat's session: new, resumed by id, or forked from another (optionally truncated at `forkAt` on agy 1.5.28+). */
  private async open(options: { resume?: string; forkFrom?: string; forkAt?: string }): Promise<void> {
    const config = this.config!;
    try {
      const init = await this.launch({ chat: true });
      const version = String(init?.agentInfo?.version ?? "");
      if (version && !TESTED_AGY.includes(version)) this.deps.write({ type: "event", event: { type: "notice", level: "warning", text: `Antigravity ${version} is untested with Cypher (tested: ${TESTED_AGY.join(", ")}).` } });
      // Per-turn fork (`_meta.jetbrains.air.fork.messageId`) requires agy >= 1.5.28. Older agy
      // versions silently ignore unknown `_meta` keys and would clone the ENTIRE parent session,
      // leaking discarded turns past the cut point; fall back to handoff instead.
      if (options.forkFrom && options.forkAt && version && !versionAtLeast(version, "1.5.28")) {
        this.log(`fork: agy ${version} does not support per-turn session/fork (requires 1.5.28+); falling back to handoff`);
        this.deps.write({ type: "forkFallback", reason: `Antigravity ${version} does not support per-turn session/fork (requires 1.5.28+).` });
        this.stopAgy();
        this.needsRestart = true;
        return;
      }
      const openSession = async () => {
        const mcpServers = this.usePluginMcp ? acpServers(config.mcpServers ?? {}) : [this.cypherServer(), ...acpServers(config.mcpServers ?? {})];
        const base = { cwd: config.cwd, mcpServers };
        const append = this.addendum();
        if (options.forkFrom) {
          const forkParams: Record<string, any> = { ...base, sessionId: options.forkFrom };
          if (options.forkAt) {
            forkParams._meta = {
              ...(append ? { antigravity: { systemPrompt: { append } } } : {}),
              jetbrains: { air: { fork: { messageId: options.forkAt } } },
            };
          }
          return this.acp!.request("session/fork", forkParams);
        }
        if (options.resume) return this.acp!.request("session/resume", { ...base, sessionId: options.resume });
        return this.acp!.request("session/new", { ...base, ...(append ? { _meta: { antigravity: { systemPrompt: { append } } } } : {}) });
      };
      let result: any;
      try {
        result = await openSession();
      } catch (error) {
        if (this.mcpHttp && !this.useStdioMcp && isMcpHttpRejection(error)) {
          this.log(`mcp-http: agy rejected HTTP MCP transport (${error instanceof Error ? error.message : String(error)}); falling back to stdio mcp-bridge.mjs`);
          await this.closeMcpHttp();
          this.useStdioMcp = true;
          result = await openSession();
        } else {
          throw error;
        }
      }
      const sessionId = String(result?.sessionId ?? options.resume ?? "");
      this.sessionId = sessionId;
      this.ownSession(sessionId);
      const finalOptions = await this.applyConfig(result?.configOptions);
      const model = config.model ?? currentValue(finalOptions, "model") ?? "";
      this.syncConfigOptions(finalOptions);
      this.sessionModel = model || undefined;
      const first = !this.mapper!.sessionId;
      this.mapper!.sessionId = sessionId;
      if (first) this.emit(this.mapper!.started({ sessionId, model, cwd: config.cwd }));
      this.needsRestart = false;
    } catch (error) {
      if (isAuthError(error)) {
        this.deps.write({ type: "auth", state: "signedOut", methods: authMethods(this.initResult) });
        this.stopAgy();
        this.needsRestart = true;
        return;
      }
      if (options.forkFrom && options.forkAt) {
        const reason = error instanceof Error ? error.message : String(error);
        this.log(`fork: session/fork at ${options.forkAt} failed (${reason}); falling back to handoff`);
        this.deps.write({ type: "forkFallback", reason });
        this.stopAgy();
        this.needsRestart = true;
        return;
      }
      this.stopAgy();
      this.needsRestart = true;
      this.emit(this.mapper!.fail(`Antigravity could not start the session: ${error instanceof Error ? error.message : String(error)}`));
    }
  }

  /** Record model display names and offered `thought_level` values from ACP `configOptions`. */
  private syncConfigOptions(options: any[] | undefined): void {
    if (!Array.isArray(options)) return;
    for (const option of optionValues(options, "model")) if (option.name) this.modelNames.set(option.value, option.name);
    const levels = optionValues(options, "thought_level").map((option) => option.value).filter(Boolean);
    if (levels.length) this.offeredThoughtLevels = levels;
  }

  /** Model, level and the pinned `default` mode, through set_config_option (§Q5, §Q3 layer 3). */
  private async applyConfig(options: any[] | undefined): Promise<any[] | undefined> {
    const config = this.config!;
    this.syncConfigOptions(options);
    const set = async (configId: string, value: string) => {
      if (currentValue(options, configId) === value) return;
      const reply = await this.acp!.request("session/set_config_option", { sessionId: this.sessionId, configId, value });
      if (Array.isArray(reply?.configOptions)) {
        options = reply.configOptions;
        this.syncConfigOptions(options);
      }
    };
    if (config.model) await set("model", config.model);
    // Only set `thought_level` when `config.reasoning` is explicitly provided; leave agy's
    // server-default effort untouched otherwise (1.5.31+).
    const level = thoughtLevel(config.reasoning, this.offeredThoughtLevels);
    if (level) await set("thought_level", level);
    // agy's other modes skip its own asks (accept-edits, auto) or change its loop (plan): never.
    if (currentValue(options, "mode") !== undefined) await set("mode", "default");
    return options;
  }

  /** Cypher's MCP server: in-process loopback Streamable HTTP by default, or legacy stdio bridge on fallback/opt-out. */
  private cypherServer(): any {
    if (this.mcpHttp && !this.useStdioMcp) {
      return this.mcpHttp.acpConfig(CYPHER_SERVER);
    }
    return { name: CYPHER_SERVER, command: this.deps.node, args: [this.deps.mcpBridge], env: [{ name: "CYPHER_AGY_SOCKET", value: this.socketPath ?? "" }] };
  }

  private async closeMcpHttp(): Promise<void> {
    const server = this.mcpHttp;
    this.mcpHttp = undefined;
    if (server) await server.close().catch(() => {});
  }

  private listTools(): McpHttpTool[] {
    return this.tools.map((tool) => ({
      name: tool.name,
      description: agyToolDescription(tool.name, tool.description),
      inputSchema: JSON.parse(JSON.stringify(tool.parameters ?? { type: "object" })),
      ...(isEagerCypherTool(tool.name) ? { _meta: { ...AGY_ALWAYS_LOAD_META } } : {}),
    }));
  }

  /** Active Cypher MCP tool name prefix for this session (plugin 1.0.3+ vs legacy session/new). */
  private get cypherPrefix(): string {
    return this.usePluginMcp ? AGY_PLUGIN_CYPHER_PREFIX : AGY_LEGACY_CYPHER_PREFIX;
  }

  /**
   * Cypher's `codemode` tool (tools/codemode.ts): scripts call the chat's other Cypher tools inside
   * QuickJS. `bash`, `wait`, and `request_permission` enforce inside their own handlers here (avoiding
   * any `predecided` key collision under `Promise.all`); other tools run through `policy.decide`.
   */
  private codemodeTool(api: CodemodeApi, tools: readonly CypherTool<any, any>[]): CypherTool<any, any> {
    const callable = tools.filter((tool) => tool.exposure !== "model-only" && tool.name !== CODEMODE_TOOL);
    return codemodeTool(api, {
      callable: () => callable,
      enabled: () => this.deps.modes?.scriptsEnabled(this) ?? true,
      check: async (name, args, { signal, toolUseId }) => {
        if (name === "bash" || name === "wait" || name === "request_permission") return undefined;
        const decision = await this.policy!.decide(`${this.cypherPrefix}${name}`, (args ?? {}) as Record<string, unknown>, this.policy!.request(signal, toolUseId));
        return decision.ok ? undefined : decision.reason;
      },
      entries: () => this.chatHost?.transcript() ?? [],
      appendEntry: (type, data) => this.chatHost!.appendEntry(type, data),
    });
  }

  private isDesktopSubRunner(): boolean {
    const config = this.config;
    if (!config || config.desktopMode !== "direct") return false;
    return (
      config.desktopImageWindow != null ||
      (Array.isArray(config.tools) && config.tools.some((tool) => tool.startsWith("desktop_")))
    );
  }

  private addendum(): string {
    const prefix = this.cypherPrefix;
    const notes = promptAddendum(this.tools).replaceAll("mcp__cypher__", prefix);
    const toolNotes = [toolSplitNote(this.tools.map((tool) => tool.name), prefix), commandsNote(this.agyCommands, prefix), notes].filter((part) => part.trim()).join("\n\n");
    const parts = this.deps.modes?.promptParts(this);
    const own = [this.config?.appendSystemPrompt, this.isDesktopSubRunner() ? AGY_DESKTOP_SUBRUNNER_MEDIA_NOTE : ""]
      .filter((part): part is string => typeof part === "string" && part.trim() !== "")
      .join("\n\n");
    return claudeAppend({
      chatRendering: parts?.chatRendering,
      own: own || undefined,
      toolNotes,
      delegation: this.deps.promptSection?.(this),
      explain: parts?.explain,
      contextFiles: parts?.contextFiles,
    });
  }

  // --- The socket: the plugin's hook and the MCP bridge -----------------------------------------

  private async listen(): Promise<void> {
    this.runDir = mkdtempSync(join(tmpdir(), "cy-agy-"));
    chmodSync(this.runDir, 0o700);
    this.socketPath = join(this.runDir, "s");
    const server = createServer((socket) => this.connection(socket));
    this.server = server;
    await new Promise<void>((resolve, reject) => {
      server.once("error", reject);
      server.listen(this.socketPath, () => resolve());
    });
    chmodSync(this.socketPath, 0o600);
    if (!this.usePluginMcp && !this.useStdioMcp) {
      const options: McpHttpServerOptions = {
        listTools: () => this.listTools(),
        callTool: (name, args, signal) => this.callTool(name, args, signal),
        log: (line) => this.log(line),
      };
      const httpServer = this.deps.createMcpHttp ? this.deps.createMcpHttp(options) : new McpHttpServer(options);
      try {
        await httpServer.listen();
        this.mcpHttp = httpServer;
      } catch (error) {
        this.log(`mcp-http: loopback server could not start (${error instanceof Error ? error.message : String(error)}); falling back to stdio mcp-bridge.mjs`);
        await httpServer.close().catch(() => {});
        this.mcpHttp = undefined;
        this.useStdioMcp = true;
      }
    }
  }

  private connection(socket: Socket): void {
    let buffer = "";
    // The hook's connection closing (agy timed the hook out or killed it, the bridge gave up) withdraws its owner question.
    const closed = new AbortController();
    /** The MCP bridge's running tools/call requests on this connection, by its MCP request id. */
    const calls = new Map<unknown, AbortController>();
    socket.on("close", () => {
      this.hookSockets.delete(socket);
      closed.abort();
    });
    socket.setEncoding("utf8");
    socket.on("error", () => {});
    socket.on("data", (chunk: string) => {
      buffer += chunk;
      let at: number;
      while ((at = buffer.indexOf("\n")) >= 0) {
        const line = buffer.slice(0, at);
        buffer = buffer.slice(at + 1);
        let message: any;
        try {
          message = JSON.parse(line);
        } catch {
          continue;
        }
        if (message?.type === "hook") {
          this.hookSockets.add(socket);
          if (this.ownerPending && socket.writable) socket.write(`${JSON.stringify({ type: "owner", pending: true })}\n`);
        }
        // agy's MCP cancellation of one call (mcp-bridge.mjs forwards notifications/cancelled).
        if (message?.type === "cancel") {
          calls.get(message.callId)?.abort();
          socket.writable && socket.write(`${JSON.stringify({ id: message.id })}\n`);
          continue;
        }
        let call: AbortController | undefined;
        if (message?.type === "tools/call" && message.callId !== undefined) {
          call = new AbortController();
          calls.set(message.callId, call);
        }
        const signal = call ? AbortSignal.any([closed.signal, call.signal]) : closed.signal;
        void this.socketRequest(message, signal).finally(() => message?.callId !== undefined && calls.delete(message.callId)).then(
          (reply) => socket.writable && socket.write(`${JSON.stringify({ id: message.id, ...reply })}\n`),
          (error) => socket.writable && socket.write(`${JSON.stringify({ id: message.id, error: String(error?.message ?? error) })}\n`),
        );
      }
    });
  }

  private async socketRequest(message: any, signal?: AbortSignal): Promise<object> {
    switch (message?.type) {
      case "hook":
        return this.hook(message.input, signal);
      case "tools/list":
        return { tools: this.listTools() };
      case "tools/call":
        return { result: await this.callTool(String(message.name ?? ""), message.arguments ?? {}, signal) };
      default:
        throw new Error(`unknown request ${JSON.stringify(message?.type)}`);
    }
  }

  /**
   * One PreToolUse from the plugin's hook (antigravity.md §Q3 layer 1). Only this driver's
   * sessions are answered; a call inside one of agy's own subagents is denied (Cypher's subagent
   * tool runs subagents as child chats, R5).
   */
  async hook(input: any, signal?: AbortSignal): Promise<{ decision: string; reason?: string }> {
    const answer = await this.hookDecision(input, signal);
    const call = input?.toolCall ?? {};
    if (answer.decision === "auto_approve" && call.id) this.allowedCalls.add(String(call.id));
    const rawName = String(call.name ?? "");
    const [resolvedName] = rawName ? agyResolvedCall(rawName, call.args, this.ownerServers) : [""];
    const label = rawName && resolvedName !== rawName ? `${rawName} (${resolvedName})` : rawName || "-";
    this.log(`policy: hook ${call.id ?? "-"} ${label} → ${answer.decision}${answer.reason ? ` (${answer.reason})` : ""}`);
    // Every refusal reads as Cypher's decision, not agy's "denied by pre-tool hook" plumbing (audit A21).
    return answer.decision === "deny" ? { ...answer, reason: agyDenyReason(answer.reason ?? "Permission denied.") } : answer;
  }

  /**
   * Inside Cypher the answer is always one of auto_approve / deny / force_ask, never agy's `allow`
   * ("no opinion": agy's own policy, which runs workspace writes unasked).
   */
  private async hookDecision(input: any, signal?: AbortSignal): Promise<{ decision: string; reason?: string }> {
    // The plugin registers PreToolUse only: any other event is not one Cypher answers for.
    if (input?.hookEventName && input.hookEventName !== "PreToolUse") return { decision: "deny", reason: `Cypher policy: unexpected hook event ${String(input.hookEventName)}.` };
    const conversation = String(input?.conversationId ?? "");
    const root = String(input?.rootConversationId ?? conversation);
    if (!this.sessions.has(conversation) && !this.sessions.has(root)) return { decision: "deny", reason: "Cypher policy: this agy session is not the chat's." };
    if (!this.sessions.has(conversation)) return { decision: "deny", reason: SUBAGENT_DENIAL };
    const call = input?.toolCall ?? {};
    const id = String(call.id ?? "");
    const name = String(call.name ?? "");
    if (!id || !name) return { decision: "deny", reason: "Cypher policy: the call has no id or name." };
    if (this.broken) return { decision: "deny", reason: this.broken };
    // Resolve lazy MCP wrappers (e.g. call_mcp_tool) with the same table the policy uses so the
    // MCP bridge's tools/call (`name`, unwrapped `args`) matches the PreToolUse decision.
    const [resolvedName, resolvedArgs] = agyResolvedCall(name, call.args, this.ownerServers);
    this.hookCalls.set(id, { name: resolvedName, args: canonical(resolvedArgs), used: false });
    return this.policy!.hook(id, name, call.args ?? {}, { ...(signal ? { signal } : {}), ownerWaitMs: (this.budget ?? hookBudget(this.pluginsDir)).ownerMs });
  }

  /** A Cypher tool agy calls through the MCP bridge: only one the hook allowed (matched by name and args). */
  private async callTool(name: string, args: Record<string, unknown>, abandoned?: AbortSignal): Promise<object> {
    const tool = this.tools.find((item) => item.name === name);
    this.trace(`tools/call ${name} (offered: ${Boolean(tool)})`);
    if (!tool) return { content: [{ type: "text", text: `Unknown tool ${name}.` }], isError: true };
    const key = canonical(agyInput(args));
    const match = [...this.hookCalls.entries()].find(
      ([id, record]) => !record.used && this.allowedCalls.has(id) && cypherToolName(record.name) === name && record.args === key,
    );
    this.trace(`tools/call ${name} matched hook call ${match?.[0] ?? "none"}`);
    if (!match) return { content: [{ type: "text", text: "Permission denied: this call was not checked by Cypher's permission policy." }], isError: true };
    match[1].used = true;
    const toolUseId = match[0];
    const controller = new AbortController();
    const forward = () => this.abandon(toolUseId, "agy's MCP request was cancelled or its connection closed");
    this.runningCalls.set(toolUseId, controller);
    if (abandoned?.aborted) forward();
    else abandoned?.addEventListener("abort", forward, { once: true });
    let result: ToolResult;
    try {
      result = await tool.handler(agyInput(args), {
        toolUseId,
        signal: controller.signal,
        chat: this.toolChat(),
        progress: (update) => {
          const text = (update.content ?? []).filter((part) => part.type === "text").map((part) => part.text).join("\n");
          if (text) this.deps.write(this.mapper!.progress(toolUseId, text));
        },
      });
    } catch (error) {
      result = { content: [{ type: "text", text: error instanceof Error ? error.message : String(error) }], isError: true };
    } finally {
      abandoned?.removeEventListener("abort", forward);
      if (this.runningCalls.get(toolUseId) === controller) this.runningCalls.delete(toolUseId);
    }
    this.trace(`tools/call ${name} handler done (isError: ${Boolean(result.isError)})`);
    this.policy!.recordResult(toolUseId, (result.details as { cypherPermissions?: any } | undefined)?.cypherPermissions);
    if (this.desktopImageWindow !== undefined && name.startsWith("desktop_")) {
      result = pruneToolResultImages(result, this.desktopImageWindow);
      if (Array.isArray(result.content) && result.content.length > 0) {
        this.conversation.push({
          type: "message",
          message: {
            role: "toolResult",
            toolCallId: toolUseId,
            toolName: name,
            content: result.content,
          },
        } as HostEntry);
        this.conversation = pruneOldDesktopScreenshots(this.conversation, this.desktopImageWindow);
      }
    }
    return callToolResult(result);
  }

  /** Apply this run's desktop screenshot sliding window (if active) to a message history array. */
  pruneDesktopHistory<T>(messages: readonly T[]): T[] {
    if (this.desktopImageWindow === undefined) return messages as T[];
    return pruneOldDesktopScreenshots(messages, this.desktopImageWindow);
  }

  /** A running Cypher call agy no longer waits for: its handler is aborted (`runningCalls`). */
  private abandon(toolUseId: string, why: string): void {
    const controller = this.runningCalls.get(toolUseId);
    if (!controller || controller.signal.aborted) return;
    this.log(`tools/call ${toolUseId} abandoned (${why}) → aborted`);
    controller.abort(new Error(`Abandoned: ${why}.`));
  }

  /** Every running Cypher call is abandoned (the turn ended, or the owner interrupted). */
  private abandonAll(why: string): void {
    for (const id of [...this.runningCalls.keys()]) this.abandon(id, why);
  }

  /** The models agy's session announced (`[id, label]` pairs), for helper/judge model selection. */
  modelEntries(): [string, string][] {
    return [...this.modelNames.entries()];
  }

  /** The chat a Cypher tool's handler gets (as the Claude driver's `checkedChat`). */
  toolChat(): any {
    const cwd = this.config!.cwd;
    const id = this.config?.model || this.sessionModel;
    return {
      cwd,
      permissions: () => this.traced("permissions", this.permissions()),
      request: (signal: AbortSignal | undefined, toolUseId: string) => this.traced("request", this.policy!.request(signal, toolUseId)),
      branch: () => this.conversation,
      shell: () => ({ shell: existsSync("/bin/bash") ? "/bin/bash" : "bash" }),
      // A call returns when its shell exits; what it started with `cmd &` keeps running (pgroups.ts).
      bashOperations: (toolUseId: string) => this.traced("bashOperations", this.groups.operations(toolUseId, existsSync("/bin/bash") ? "/bin/bash" : "bash")),
      predecided: (toolUseId: string) => this.policy?.takePredecided(toolUseId),
      factoryContext: {
        cwd,
        sessionManager: { getSessionId: () => this.sessionId ?? "", getSessionFile: () => undefined, getBranch: () => this.conversation },
        ...(id ? { model: piToolModel(id) } : {}),
        thinkingLevel: this.config?.reasoning ?? undefined,
      },
      dialogs: (toolUseId: string) => dialogUi(this.ask, toolUseId || null),
      agentDir: this.deps.agentDir,
    };
  }

  // --- agy → driver --------------------------------------------------------------------------

  private agyNotification(method: string, params: any): void {
    if (method !== "session/update") return;
    const update = params?.update;
    if (update?.sessionUpdate === "available_commands_update") for (const command of update.availableCommands ?? []) if (command?.name) this.agyCommands.add(String(command.name));
    if (update?.sessionUpdate === "config_option_update") this.syncConfigOptions(update.configOptions);
    // §Q3 layer 4: a call that ran without Cypher's allow means the gate failed: stop the turn.
    // Only `completed` proves it ran: agy announces `tool_call` in_progress as it STARTS the hook,
    // before any decision (probe 3's wire: the hook's start and the in_progress frame share a
    // millisecond; live smoke 2026-12-08), and a denied or rejected call ends `failed`. A record is
    // not enough: a hook killed while the owner was still deciding leaves a record with no allow (N2).
    if ((update?.sessionUpdate === "tool_call" || update?.sessionUpdate === "tool_call_update") && update.status === "completed") {
      const id = String(update.toolCallId ?? "");
      if (id && !this.allowedCalls.has(id) && !this.broken) this.gateFailed(String(update.name ?? "a tool"));
    }
    // agy gave up on a call still running here (its 3-minute MCP cut): the call is abandoned.
    if ((update?.sessionUpdate === "tool_call" || update?.sessionUpdate === "tool_call_update") && update.status === "failed") {
      const id = String(update.toolCallId ?? "");
      if (id) this.abandon(id, "agy marked the call failed");
    }
    this.emit(this.mapper!.update(update));
  }

  /** agy ran a call the hook never decided: cancel the turn, warn, and refuse every call until the plugin is checked again. */
  private gateFailed(tool: string): void {
    this.log(`policy: ${tool} ran with no Cypher decision → cancel`);
    this.broken = `Cypher policy: Antigravity ran ${tool} without a Cypher decision; nothing more runs in this chat until its plugin checks out.`;
    this.deps.write({ type: "event", event: { type: "notice", level: "warning", text: `Antigravity ran ${tool} without a Cypher decision; the turn was stopped.` } });
    if (this.sessionId) this.acp?.notify("session/cancel", { sessionId: this.sessionId });
    this.needsRestart = true;
  }

  private async agyRequest(method: string, params: any): Promise<unknown> {
    switch (method) {
      case "session/request_permission":
        return this.requestPermission(params);
      case "elicitation/create":
        return this.elicitation(params);
      default:
        // fs/* and terminal/* were not offered in initialize.
        throw new RpcError(-32601, `Cypher does not offer ${method}.`);
    }
  }

  /** §Q3 layer 2: answered from the decision recorded for the toolCallId; no record → reject. */
  private async requestPermission(params: any): Promise<object> {
    const call = params?.toolCall ?? {};
    const id = String(call.toolCallId ?? "");
    const options: any[] = Array.isArray(params?.options) ? params.options : [];
    const pick = (kinds: string[]) => options.find((option) => kinds.includes(option?.kind))?.optionId;
    const allow = pick(["allow_once"]) ?? pick(["allow_always"]);
    const reject = pick(["reject_once"]) ?? pick(["reject_always"]);
    const refuse = () => (reject ? { outcome: { outcome: "selected", optionId: reject } } : { outcome: { outcome: "cancelled" } });
    if (!id || !this.policy?.has(id) || this.broken) {
      this.log(`policy: request_permission ${id || "-"} → reject (${this.broken ? "gate broken" : "no Cypher decision recorded"})`);
      return refuse();
    }
    const verdict = await this.policy.canUseTool(String(call.name ?? ""), agyInput(call.args ?? call.rawInput), { toolUseID: id });
    const allowed = verdict.behavior === "allow" && Boolean(allow);
    if (allowed) this.allowedCalls.add(id);
    this.log(`policy: request_permission ${id} → ${allowed ? "allow" : "reject"} (recorded)`);
    return allowed ? { outcome: { outcome: "selected", optionId: allow } } : refuse();
  }

  /** agy's ask_question: one owner question per field, as ask_user's dialog (Other text supported). */
  private async elicitation(params: any): Promise<object> {
    const properties: Record<string, any> = params?.requestedSchema?.properties ?? {};
    const toolUseId = params?.toolCallId ? String(params.toolCallId) : null;
    const content: Record<string, unknown> = {};
    for (const [key, field] of Object.entries(properties)) {
      if (key.endsWith("_other")) continue;
      const multi = field?.type === "array";
      const choices: any[] = (multi ? field?.items?.oneOf ?? field?.items?.anyOf : field?.oneOf ?? field?.anyOf) ?? [];
      const title = String(field?.title ?? field?.description ?? params?.message ?? "");
      const labels = await this.ask({ id: "", header: title, question: title, options: choices.map((choice) => String(choice.title ?? choice.const)), multiSelect: multi }, toolUseId, undefined);
      // Withdrawn by an interrupt: cancel; dismissed by the owner: decline (vector `requests`, elicitation notes).
      if (!labels?.length) return { action: this.interruptTimer ? "cancel" : "decline" };
      const consts = labels.map((label) => choices.find((choice) => String(choice.title ?? choice.const) === label)?.const);
      const other = labels.filter((_, index) => consts[index] === undefined);
      const known = consts.filter((value) => value !== undefined);
      if (known.length) content[key] = multi ? known : known[0];
      if (other.length) {
        if (`${key}_other` in properties) content[`${key}_other`] = other.join(", ");
        else if (!known.length) content[key] = other.join(", ");
      }
    }
    return { action: "accept", content };
  }

  private agyExited(child: ChildProcess, code: number | null, signal: NodeJS.Signals | null): void {
    if (child !== this.child) return;
    this.child = undefined;
    this.needsRestart = true;
    this.setBackgroundActivity("delivery", false);
    if (this.interruptTimer) {
      clearTimeout(this.interruptTimer);
      this.interruptTimer = undefined;
      if (this.mapper?.turnOpen) this.emit(this.mapper.interrupted());
      return;
    }
    if (this.closing || !this.mapper?.turnOpen) return;
    this.mapper.abandon();
    this.emit(this.mapper.fail(`Antigravity exited (${signal ?? `code ${code}`}).`));
  }

  // --- Turns -----------------------------------------------------------------------------------

  private async send(frame: { uuid?: string; text?: string; attachments?: string[] }): Promise<void> {
    if (!this.config || !this.mapper) return;
    // Every engine send after the run's first went through the engine's steer ledger, which retires
    // one entry per Steered line. Mid-turn, agy's own boundary is that line (N1); on a parked
    // session the send opens a turn and its line goes out now, else the answered prompt is
    // re-dispatched when this run ends (live 2026-12-11: turn 2 ran twice after a Pi settings change).
    if (this.sends++ > 0 && !this.mapper.turnOpen) this.emit(this.mapper.parkedSend());
    const text = frame.text ?? "";
    const command = COMMAND.exec(text.trim());
    const reply: ModeReply | undefined = command
      ? (this.deps.command?.(command[1]!, command[2] ?? "", this) ?? this.deps.modes?.command(command[1]!, command[2] ?? "", this))
      : undefined;
    if (reply && !("prompt" in reply)) {
      return this.commandReply(reply);
    }
    const native = this.config.nativeCommands ?? AGY_OFFERED_COMMANDS;
    if (!reply && command && this.agyCommands.has(command[1]!) && !native.includes(command[1]!)) {
      return this.commandReply({ text: refusedCommandText(command[1]!), level: "warning" });
    }
    if (this.broken && !this.mapper.turnOpen) {
      // Checked again on the next send: a plugin that is back in place lets the chat go on.
      if (pluginState(this.pluginsDir).state === "ok") this.broken = undefined;
      else return void this.emit(this.mapper.fail(this.broken));
    }
    if (this.needsRestart && !this.mapper.turnOpen) {
      this.stopAgy();
      await this.open({ resume: this.sessionId ?? this.config.resume ?? undefined });
      if (this.needsRestart) return;
    }
    if (!this.acp || this.acp.isClosed) return void this.emit(this.mapper.fail("Antigravity is not running."));
    const nativeCmd = !reply && Boolean(command && native.includes(command[1]!));
    const compact = nativeCmd && command![1] === "compact";
    let promptText = reply ? reply.prompt : text;
    if (!reply && !nativeCmd && this.translation) {
      const stops = this.stops;
      promptText = await this.translation.input(promptText);
      if (this.closing || this.stops !== stops) return;
    }
    this.prompt(promptText, reply ? [] : (frame.attachments ?? []), compact);
    if (!this.outboxRecovered) {
      this.outboxRecovered = true;
      this.deps.started?.(this);
    }
  }

  /**
   * A message the driver itself puts into the chat (a background subagent's result, a child's
   * message): a prompt of its own, a steer when a turn is open, as the Claude driver's `deliver`.
   * False when agy is not running (the caller keeps it owed).
   */
  deliver(text: string): boolean {
    if (!this.mapper || !this.acp || this.acp.isClosed || this.closing || this.needsRestart) return false;
    this.setBackgroundActivity("delivery", true);
    this.prompt(text, [], false);
    return true;
  }

  private prompt(text: string, attachments: string[], compact: boolean): void {
    this.conversation.push({ type: "message", message: { role: "user", content: text } });
    const prompt: any[] = [{ type: "text", text }];
    if (!compact) {
      const note = this.deps.note?.(this);
      if (note) prompt.unshift({ type: "text", text: `${note}\n\n` });
    }
    // agy keeps a cancelled prompt in its history with no reply, and answered it first at the next
    // send (audit A9: a stopped 400-word story written out before the new request). The next prompt
    // says so, in a part of its own ahead of the owner's words, as Pi and Claude leave a stop alone.
    if (this.stoppedByOwner && !compact) {
      this.stoppedByOwner = false;
      prompt.unshift({ type: "text", text: `${STOPPED_NOTE}\n\n` });
    }
    const caps = this.initResult?.agentCapabilities?.promptCapabilities;
    const agyVersion = String(this.initResult?.agentInfo?.version ?? "");
    const supportsAudio = caps?.audio === true;
    const supportsEmbeddedMedia =
      supportsAudio || (caps?.embeddedContext === true && Boolean(agyVersion) && versionAtLeast(agyVersion, "1.5.27"));
    const supportsHeif = Boolean(agyVersion) && versionAtLeast(agyVersion, "1.6.5");
    let totalInlineBytes = 0;
    for (const path of attachments) {
      const ext = extname(path).toLowerCase();
      let kind: "image" | "audio" | "resource" | undefined;
      let mimeType: string | undefined;
      if (IMAGE_TYPES[ext]) {
        kind = "image";
        mimeType = IMAGE_TYPES[ext];
      } else if (supportsHeif && HEIF_IMAGE_TYPES[ext]) {
        kind = "image";
        mimeType = HEIF_IMAGE_TYPES[ext];
      } else if (supportsAudio && AUDIO_TYPES[ext]) {
        kind = "audio";
        mimeType = AUDIO_TYPES[ext];
      } else if (supportsEmbeddedMedia && RESOURCE_MEDIA_TYPES[ext]) {
        kind = "resource";
        mimeType = RESOURCE_MEDIA_TYPES[ext];
      }
      if (!kind || !mimeType) continue;
      try {
        const st = statSync(path);
        if (!st.isFile() || st.size <= 0) {
          this.log(`attachment skipped (empty or not a regular file): ${path}`);
          continue;
        }
        if (st.size > MAX_INLINE_MEDIA_FILE_BYTES) {
          this.log(`attachment skipped (exceeds 20 MiB inline limit: ${st.size} bytes): ${path}`);
          continue;
        }
        if (totalInlineBytes + st.size > MAX_INLINE_MEDIA_TOTAL_BYTES) {
          this.log(`attachment skipped (exceeds 30 MiB per-prompt inline media limit): ${path}`);
          continue;
        }
        const data = readFileSync(path).toString("base64");
        totalInlineBytes += st.size;
        if (kind === "image") {
          prompt.push({ type: "image", mimeType, data });
        } else if (kind === "audio") {
          prompt.push({ type: "audio", mimeType, data });
        } else {
          prompt.push({
            type: "resource",
            resource: { uri: pathToFileURL(path).href, mimeType, blob: data },
          });
        }
      } catch (error) {
        process.stderr.write(`agy-driver: an attachment could not be read: ${String(error)}\n`);
      }
    }
    let id: number | undefined;
    // The reply in stream order (acp-client.ts `InOrder`): a steered prompt's end_turn and the next
    // model call's first text often reach us in one read; the Steered line must fall between them.
    const reply = this.acp!.request(
      "session/prompt",
      { sessionId: this.sessionId, prompt },
      (rpcId) => {
        id = rpcId;
        this.mapper!.prompt(rpcId, { compact });
      },
      {
        result: (result) => this.promptDone(() => this.mapper!.reply(id, result ?? {})),
        error: (error) => this.promptDone(() => (this.interruptTimer ? [] : this.mapper!.replyError(id, error instanceof Error ? error.message : String(error)))),
      },
    );
    // Handled in order above; the promise only must not go unhandled.
    reply.catch(() => {});
  }

  private promptDone(lines: () => Line[]): void {
    const out = lines();
    // The turn is over: agy waits for no call any more.
    if (!this.mapper!.turnOpen) this.abandonAll("the turn ended");
    if (!this.mapper!.turnOpen && this.interruptTimer) {
      clearTimeout(this.interruptTimer);
      this.interruptTimer = undefined;
    }
    const finishEmit = () => {
      this.emit(out);
      if (!this.mapper!.turnOpen) this.setBackgroundActivity("delivery", false);
    };
    if (this.translation) {
      const doneLine = out.find((line: any) => line?.event?.type === "done") as any;
      const steered = out.some((line: any) => line?.event?.type === "steered");
      if ((doneLine || steered) && this.stepText.trim()) {
        const text = this.stepText;
        this.stepText = "";
        void this.translation.assistant({ message: { content: [{ type: "text", text }] } });
      }
      if (doneLine) {
        const aborted = doneLine.event?.status === "interrupted";
        void this.translation
          .settle(aborted)
          .catch(() => {})
          .finally(finishEmit);
        return;
      }
    }
    finishEmit();
  }

  /** A driver-handled or refused command's answer (mirrors claude-driver/driver.ts `commandReply`). */
  private commandReply(reply: string | { text: string; level: "info" | "warning" | "error" }): void {
    const { text, level } = typeof reply === "string" ? { text: reply, level: "warning" as const } : reply;
    const done = (result: string | null) =>
      this.deps.write({ type: "event", event: { type: "done", status: "completed", result, error: null, sessionId: this.mapper!.sessionId ?? null } });
    if (level === "error") {
      this.deps.write({ type: "event", event: { type: "error", message: text } });
      if (!this.mapper!.turnOpen) done(null);
      return;
    }
    if (this.mapper!.turnOpen) {
      this.deps.write({ type: "event", event: { type: "notice", level, text } });
      return;
    }
    this.deps.write({ type: "event", event: { type: "textDelta", text } });
    done(text);
  }

  async interrupt(): Promise<void> {
    this.stops++;
    this.withdrawAll();
    this.abandonAll("the owner interrupted");
    // The running bash calls' groups; background jobs (`cmd &`) stay until the driver closes (§6.3).
    this.groupsMade?.reapRunning();
    if (!this.mapper?.turnOpen || this.interruptTimer) return;
    this.stoppedByOwner = true;
    if (this.sessionId) this.acp?.notify("session/cancel", { sessionId: this.sessionId });
    // agy answers a cancel in ~0.5 s; one that hangs is stopped (SIGTERM, then SIGKILL) and resumed on the next send.
    this.interruptTimer = setTimeout(() => {
      const child = this.child;
      if (!child) {
        this.interruptTimer = undefined;
        this.emit(this.mapper!.interrupted());
        return;
      }
      this.killChild(child);
    }, this.deps.cancelWaitMs ?? CANCEL_WAIT_MS);
    this.interruptTimer.unref?.();
  }

  private killChild(child: ChildProcess): void {
    try {
      child.kill("SIGTERM");
    } catch {}
    const hard = setTimeout(() => {
      if (child.exitCode === null && child.signalCode === null) {
        try {
          child.kill("SIGKILL");
        } catch {}
      }
    }, this.deps.killWaitMs ?? KILL_WAIT_MS);
    hard.unref?.();
  }

  private stopAgy(): void {
    const child = this.child;
    this.child = undefined;
    this.setBackgroundActivity("delivery", false);
    if (child) {
      try {
        child.stdin?.end();
      } catch {}
      this.killChild(child);
    }
    this.acp = undefined;
  }

  private async level(frame: { sandbox?: string | null; reasoning?: string | null }): Promise<void> {
    if (!this.config) return;
    if (frame.reasoning !== undefined && frame.reasoning !== this.config.reasoning) {
      this.config.reasoning = frame.reasoning;
      const level = thoughtLevel(frame.reasoning, this.offeredThoughtLevels);
      if (level && this.acp && !this.needsRestart) {
        try {
          const reply = await this.acp.request("session/set_config_option", { sessionId: this.sessionId, configId: "thought_level", value: level });
          if (Array.isArray(reply?.configOptions)) this.syncConfigOptions(reply.configOptions);
        } catch (error) {
          process.stderr.write(`agy-driver: thought_level was not applied: ${String(error)}\n`);
        }
      }
    }
    if (frame.sandbox !== undefined && frame.sandbox !== this.config.sandbox) {
      const sandboxed = (level: string | null | undefined) => Boolean(level) && level !== "full-access" && level !== "danger-full-access";
      const restart = sandboxed(frame.sandbox) !== sandboxed(this.config.sandbox);
      this.config.sandbox = frame.sandbox;
      // `--sandbox` is per process: the next prompt starts agy again and resumes the session (§Q4).
      if (restart) this.needsRestart = true;
    }
  }

  async close(): Promise<void> {
    if (this.closing) return;
    this.closing = true;
    this.backgroundSources.clear();
    this.syncBackgroundActivity();
    this.withdrawAll();
    if (this.acp && this.sessionId && !this.acp.isClosed) {
      await Promise.race([this.acp.request("session/close", { sessionId: this.sessionId }).catch(() => {}), new Promise((resolve) => setTimeout(resolve, 2000).unref())]);
    }
    this.stopAgy();
    this.groupsMade?.reapAll();
    this.deps.closed?.(this);
    await this.closeMcpHttp();
    this.server?.close();
    if (this.runDir) rmSync(this.runDir, { recursive: true, force: true });
    this.deps.exit?.(0);
  }

  // --- The short-lived driver: models, sign-in -------------------------------------------------

  private async check<T>(frame: any, body: (acp: AcpClient) => Promise<T>): Promise<void> {
    this.config = { cwd: frame.cwd ?? process.cwd(), agyPath: frame.agyPath ?? null };
    try {
      await this.launch({ chat: false });
      await body(this.acp!);
    } catch (error) {
      if (isAuthError(error)) this.deps.write({ type: "auth", state: "signedOut", methods: authMethods(this.initResult) });
      else this.deps.write({ type: "event", event: { type: "error", message: `Antigravity: ${error instanceof Error ? error.message : String(error)}` } });
    } finally {
      this.stopAgy();
      this.deps.exit?.(0);
    }
  }

  /** `listModels`: initialize + session/new + session/close (no prompt, no quota), then `agyModels`. */
  listModels(frame: any): Promise<void> {
    return this.check(frame, async (acp) => {
      const session = await acp.request("session/new", { cwd: this.config!.cwd, mcpServers: [] });
      const options: any[] = session?.configOptions ?? [];
      const models = optionValues(options, "model");
      const levels = optionValues(options, "thought_level").map((option) => option.value);
      this.deps.write({
        type: "agyModels",
        models: models.map((model) => ({ id: model.value, name: model.name ?? model.value, levels })),
        current: { model: currentValue(options, "model") ?? null, level: currentValue(options, "thought_level") ?? null },
        tier: session?._meta?.antigravity?.tier ?? null,
      });
      if (session?.sessionId) await acp.request("session/close", { sessionId: session.sessionId }).catch(() => {});
    });
  }

  /** `signIn {method}`: ACP authenticate (agy opens the browser itself; Cypher never sees a credential). */
  signIn(frame: any): Promise<void> {
    return this.check(frame, async (acp) => {
      await acp.request("authenticate", { methodId: String(frame.method ?? "oauth-personal") });
      this.deps.write({ type: "auth", state: "signedIn", methods: authMethods(this.initResult) });
    });
  }

  /** `signOut`: ACP logout. */
  signOut(frame: any): Promise<void> {
    return this.check(frame, async (acp) => {
      await acp.request("logout", {});
      this.deps.write({ type: "auth", state: "signedOut", methods: authMethods(this.initResult) });
    });
  }
}

function authMethods(init: any): string[] {
  return (Array.isArray(init?.authMethods) ? init.authMethods : []).map((method: any) => String(method?.id ?? "")).filter(Boolean);
}

function currentValue(options: any[] | undefined, id: string): string | undefined {
  const option = (options ?? []).find((item) => item?.id === id || item?.category === id);
  return typeof option?.currentValue === "string" ? option.currentValue : undefined;
}

function optionValues(options: any[], id: string): { value: string; name?: string }[] {
  const option = options.find((item) => item?.id === id || item?.category === id);
  return Array.isArray(option?.options) ? option.options : [];
}

/** A stable JSON form for matching an MCP call to its hook record (key order does not matter). */
function canonical(value: unknown): string {
  const sort = (item: any): any => (Array.isArray(item) ? item.map(sort) : item && typeof item === "object" ? Object.fromEntries(Object.keys(item).sort().map((key) => [key, sort(item[key])])) : item);
  return JSON.stringify(sort(value ?? {}));
}

function envBool(value: string | undefined): boolean {
  if (!value) return false;
  const normalized = value.trim().toLowerCase();
  return normalized !== "" && normalized !== "0" && normalized !== "false";
}

function isMcpHttpRejection(error: unknown): boolean {
  if (isAuthError(error)) return false;
  if (!(error instanceof RpcError)) return false;
  if (/\bfork\b|\bmessageId\b/i.test(error.message)) return false;
  return error.code === -32602 || /\b(mcp|http|transport|streamable|unsupported)\b/i.test(error.message);
}
