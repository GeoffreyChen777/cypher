/**
 * The Claude runtime's Node driver: one per chat, one long-lived `query()` whose prompt is a
 * never-ending input iterable (docs/design/runtimes.md §2, §3). The wire is
 * protocol/vectors/agent-events-v1.json: JSONL control frames in (`start`, `send`, `interrupt`,
 * `answer`, `level`, `close`), `{"type":"event","event":AgentEvent}` lines and the driver
 * frames `ready`, `policyAsk`, `askWithdrawn`, `reaped` out.
 *
 * Everything runtime-specific is injected (`DriverDeps`): the SDK's `query`, the tool server's
 * SDK functions, the tool descriptors and the chat's Permissions, so the unit tests run it
 * against a fake `query()`; `main.mjs` passes the real ones from the Runtime bundle.
 */
import { randomUUID } from "node:crypto";
import { copyFileSync, existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { extname, join } from "node:path";

import type { Permissions } from "../policy/core.ts";
import type { HostEntry } from "../policy/host.ts";
import type { AskUserChat } from "../tools/ask-user.ts";
import type { CheckedChat } from "../tools/checked-tools.ts";
import { claudeAppend } from "../features/prompt-blocks.ts";
import { CODEMODE_TOOL, codemodeTool } from "../tools/codemode.ts";
import type { CodemodeApi } from "../tools/codemode.ts";
import { parseDesktopImageWindow, pruneOldDesktopScreenshots, pruneToolResultImages } from "../tools/desktop-image-pruning.ts";
import { sdkServer } from "../tools/sdk.ts";
import type { SdkApi } from "../tools/sdk.ts";
import type { CypherTool, ToolResult } from "../tools/tool.ts";
import { ClaudeChatHost, ClaudePolicy, dialogUi, stagedSidecarName } from "./claude-host.ts";
import type { ChatModes, ModeReply } from "./chat-modes.ts";
import { ChatFastMode } from "./fast-mode.ts";
import type { ChatTranslation } from "./translation.ts";
import type { Question } from "./claude-host.ts";
import { Mapper } from "./mapper.ts";
import type { Line } from "./mapper.ts";
import { ProcessGroups } from "./pgroups.ts";
import { CYPHER_PREFIX } from "./tool-kinds.ts";
import { ARTIFACT_ALLOWED, ARTIFACT_BUILTINS_OFF, ARTIFACT_DISALLOWED, ARTIFACTS_SWITCH } from "../policy/claude-artifacts.ts";

export const WIRE = { major: 1, minor: 0 };
export const DRIVER_VERSION = "0.1.0";

/** CC's built-ins a Claude chat runs (§4); everything that writes or executes is a Cypher tool. `Artifact`
 *  switches on CC's `claude-artifacts` server (CLI 2.1.341+), whose tools come from policy/claude-artifacts.ts. */
export const BUILTIN_TOOLS = ["Read", "Glob", "WebSearch", "WebFetch", "TodoWrite", ARTIFACTS_SWITCH];
/** What CC would add unasked, or must never run here (D3, D4): the Artifacts tools the table keeps off
 *  (comments, the database, watch, declare_capabilities) are removed from the model's list here, so they never ask; signed out,
 *  CC offers the old comment and data built-ins instead, also removed. */
export const DISALLOWED_TOOLS = [...ARTIFACT_BUILTINS_OFF, "Bash", "KillShell", "Edit", "Write", "NotebookEdit", "Grep", "Agent", "Task", "ExitPlanMode", "EnterPlanMode", "Skill", ...ARTIFACT_DISALLOWED];
// Removed 2026-12-14 (docs/development/permission-runtime-gaps.md item 5): BashOutput, MultiEdit, LS and SlashCommand,
// no CLI 2.1.346 built-ins (claude-sdk-artifacts.md §9 item 8). `tools` (BUILTIN_TOOLS) is the allowlist, so a name
// outside it is never offered whether or not it is listed here.
/** The tools CC's init may list for the built-ins the driver asked for (beyond their own names). */
export function builtinOffers(builtins: readonly string[]): string[] {
  return builtins.includes(ARTIFACTS_SWITCH) ? [...ARTIFACT_ALLOWED] : [];
}

export type StartConfig = {
  cwd: string;
  model?: string | null;
  reasoning?: string | null;
  fastMode?: boolean;
  sandbox?: string | null;
  resume?: string | null;
  resumeSessionAt?: string | null;
  forkSession?: boolean;
  /** A profile's tools as CC names (`mcp__cypher__<name>` for Cypher's): a child's (§6.4), a workspace thread's or a
   *  pass's (Rust's `pi::locked_tools`, the list Pi's `--tools` gets); absent: all. */
  tools?: string[] | null;
  /** `false`: a one-shot run (a title, a progress reading, a summary; Rust's
   *  `RunHostContext::one_shot`): the SDK's `persistSession: false` and no sidecar, so nothing of
   *  it lands in ~/.claude/projects. Absent (an older engine) or true: a chat, kept (D2). */
  persistSession?: boolean | null;
  configDir?: string | null;
  appendSystemPrompt?: string | null;
  mcpServers?: Record<string, unknown> | null;
  botToolsModule?: string | null;
  memoryToolsModule?: string | null;
  desktopToolsModule?: string | null;
  /** Computer Use tool exposure mode (`"direct"` or `"run"`), omitted when inactive. */
  desktopMode?: "direct" | "run" | null;
  /** Sliding-window screenshot retention limit for dedicated desktop sub-runs. */
  desktopImageWindow?: number | null;
  /** The app-shipped prompt files the engine loads into every Pi with `-e` (crates/harness/src/pi/chat-rendering.ts,
   *  explain.ts; docs/design/commands.md §1.2): the chat-rendering block and `/explain`. Absent (an older engine): none. */
  chatRenderingModule?: string | null;
  explainModule?: string | null;
  translation?: unknown;
  /** The Claude Code commands passed through as a prompt (docs/design/commands.md §2.3); every
   *  other command CC lists is refused. Absent (an older engine): `["compact"]`. */
  nativeCommands?: string[] | null;
};

/**
 * Claude Code's own commands (`system/init.slash_commands` under `settingSources: []`, SDK
 * 0.3.321, docs/design/commands.md §2.3), known before the first init arrives: a prompt naming one
 * of them is refused unless the start config's `nativeCommands` passes it, because each changes
 * state behind Cypher's back (`/clear` drops CC's conversation while Cypher's transcript keeps
 * it; `/model`, `/effort`, `/fast` bypass the chat's config; `/goal` would shadow Cypher's). The
 * init's own list is added to this one when it comes.
 */
export const CLAUDE_CODE_COMMANDS = [
  "compact", "clear", "context", "model", "effort", "fast", "goal", "config", "init", "mcp", "agents", "rename", "color",
  "output-style", "autocompact", "focus", "heapdump", "import", "reload-plugins", "reload-skills", "usage",
  "usage-credits", "extra-usage", "insights", "recap", "doctor", "security-review", "ultrareview", "code-review",
  "simplify", "verify", "debug", "batch", "loop", "schedule", "advisor", "deep-research", "design", "design-sync",
  "design-consent", "design-revoke", "dataviz", "update-config", "fewer-permission-prompts", "auto-mode-setup",
  "send-to-project", "claude-api", "workflow-authoring", "workflow-launch-exec", "__remote-workflow", "run",
  "run-skill-generator", "plugin-authoring", "skill-doctor", "list-agents", "team-onboarding",
] as const;

/** What the owner reads when a Claude Code command is refused. */
export function refusedCommandText(name: string): string {
  return `/${name} is a Claude Code command Cypher doesn't run.`;
}

/** What the driver needs from Query (a subset; optional methods are probed). */
export interface QueryLike extends AsyncIterable<any> {
  interrupt(): Promise<unknown>;
  close(): void;
  applyFlagSettings?(settings: Record<string, unknown>): Promise<void>;
  setMaxThinkingTokens?(tokens: number | null): Promise<void>;
  supportedCommands?(): Promise<{ name: string; description?: string }[]>;
  supportedModels?(): Promise<{ value: string; supportsFastMode?: boolean }[]>;
}

export interface DriverDeps {
  query(args: { prompt: AsyncIterable<any>; options: Record<string, any> }): QueryLike;
  /** The SDK functions the tool server is built with (createSdkMcpServer, tool, zod). */
  sdk: SdkApi;
  /** stdout: one JSON object per line. */
  write(frame: object): void;
  versions: { sdk: string; cli: string };
  /** The chat's Cypher tool descriptors (checked tools, ask_user, bot/memory from the config's modules). */
  tools(config: StartConfig, driver: Driver): Promise<CypherTool<any, any>[]>;
  /** The chat's Permissions (one per driver). */
  permissions(config: StartConfig): Permissions;
  /** The judge's one completion (a tool-less query()); undefined: no judge. */
  complete?(system: string, prompt: string, signal: AbortSignal): Promise<string | undefined>;
  /** The owner's shell for `bash`. */
  shell?(): { shellPath?: string; commandPrefix?: string; shell: string };
  /** What Pi's tool factories take as their last argument. */
  factoryContext?(cwd: string): unknown;
  mint?: () => string;
  /** How long an interrupt waits for CC's result before ending the turn itself (5 s). */
  interruptFallbackMs?: number;
  pidFile?: string;
  exit?(code: number): void;
  /** A resumed session's earlier messages (SDK getSessionMessages): the judge's conversation so far. */
  history?(sessionId: string, cwd: string): Promise<any[]>;
  /** Extra query options (tests, the CC executable). */
  extraOptions?: Record<string, unknown>;
  /** The chat's translation (§7.1, claude-driver/translation.ts); undefined: none. */
  translation?(driver: Driver): ChatTranslation | undefined | Promise<ChatTranslation | undefined>;
  /** The agent dir (Fast mode's default in settings.json); else PI_CODING_AGENT_DIR. */
  agentDir?: string;
  /** Once, when the driver's first prompt has gone to CC (the sidecar's entries are read by
   *  then): the background subagents' outbox is gone through here (tools/subagent.ts
   *  `recover`), so what the chat is owed follows the owner's prompt as a steer would, never a
   *  turn of its own ahead of it. */
  started?(driver: Driver): void;
  /** A section the chat's prompt ends with (the subagents' delegation section, tools/subagent.ts), read once at start. */
  promptSection?(driver: Driver): string | undefined;
  /** Text the model must read ahead of the next message given to CC, once (a delegation change
   *  since the prompt's start, claude-driver/subagents.ts `note`); undefined: none. */
  note?(driver: Driver): string | undefined;
  /** A `/name args` prompt the chat answers itself (the subagents' commands; `/fast` is the
   *  driver's own): what to tell the owner. undefined: not one of them, so it goes to CC. */
  command?(name: string, args: string, driver: Driver): { text: string; level: "info" | "warning" | "error" } | undefined;
  /** The prompt blocks and per-chat modes (`/explain`, `/scripts`; claude-driver/chat-modes.ts). */
  modes?: ChatModes;
  /** `@earendil-works/pi-codemode`, for the chat's `codemode` tool (tools/codemode.ts); undefined: no scripts. */
  codemode?: CodemodeApi;
  /** The driver closes (before it exits): the subagents' channel ends. */
  closed?(driver: Driver): void;
  /** The chat's id (runtime.ts passes CYPHER_CHAT_ID, which the engine sets): names its staged sidecar. */
  chatId?: string;
}

/** A prompt that is a slash command: its name and the text after it. */
const COMMAND = /^\/([A-Za-z0-9][\w:.-]*)(?:\s+([\s\S]*))?$/;

/** CC's input: pushed messages, never ending until closed. */
class InputQueue implements AsyncIterable<any> {
  private items: any[] = [];
  private wake: (() => void) | undefined;
  private closed = false;
  push(message: any): void {
    this.items.push(message);
    this.wake?.();
  }
  close(): void {
    this.closed = true;
    this.wake?.();
  }
  async *[Symbol.asyncIterator]() {
    while (true) {
      while (this.items.length) yield this.items.shift();
      if (this.closed) return;
      await new Promise<void>((resolve) => (this.wake = resolve));
      this.wake = undefined;
    }
  }
}

const IMAGE_TYPES: Record<string, string> = { ".png": "image/png", ".jpg": "image/jpeg", ".jpeg": "image/jpeg", ".gif": "image/gif", ".webp": "image/webp" };

/**
 * The chat's model as Pi's tool factories read it from their context (`ctx.model`): Pi's `read`
 * checks `model.input.includes("image")` on every call and `bash` exports `PI_PROVIDER`/`PI_MODEL`.
 * Every Claude model takes text and images.
 */
export function piToolModel(id: string): { provider: string; id: string; input: string[] } {
  return { provider: "claude-code", id, input: ["text", "image"] };
}

/** CC's transcript folder for a cwd (`~/.claude/projects/<cwd with every non-alphanumeric as ->`). */
export function transcriptDir(cwd: string, configDir?: string | null): string {
  return join(configDir || join(homedir(), ".claude"), "projects", cwd.replace(/[^A-Za-z0-9]/g, "-"));
}

/** A reasoning word as CC's effort (null: thinking off). */
function effortOf(reasoning: string | null | undefined): string | null | undefined {
  if (reasoning === undefined || reasoning === null || reasoning === "") return undefined;
  if (reasoning === "off" || reasoning === "none") return null;
  if (reasoning === "minimal") return "low";
  return ["low", "medium", "high", "xhigh", "max"].includes(reasoning) ? reasoning : undefined;
}

/**
 * The judge's model on this runtime: `config.judge.model` is a Pi `provider/model` id; a
 * claude-bridge one names a Claude Code model, any other provider's is not reachable from here,
 * so the chat's own model judges (as Pi's adapter falls back to the chat's model).
 */
export function judgeModel(configured: string | undefined): string | undefined {
  if (!configured) return undefined;
  if (configured.startsWith("claude-bridge/")) return configured.slice("claude-bridge/".length);
  return configured.includes("/") ? undefined : configured;
}

export class Driver {
  readonly deps: DriverDeps;
  config: StartConfig | undefined;
  mapper: Mapper | undefined;
  policy: ClaudePolicy | undefined;
  chatHost: ClaudeChatHost | undefined;
  groups: ProcessGroups;
  query: QueryLike | undefined;
  private input = new InputQueue();
  /** uuids pushed and not yet completed/cancelled by CC (send is idempotent by uuid). */
  private pending = new Set<string>();
  conversation: HostEntry[] = [];
  private asks = new Map<string, { resolve: (labels: string[] | undefined) => void; toolUseId: string | null }>();
  private askSeq = 0;
  private turnOpen = false;
  private swallowResult = false;
  private interruptTimer: ReturnType<typeof setTimeout> | undefined;
  private permissionsMade: Permissions | undefined;
  private allowed = new Set<string>();
  private ownerServers: string[] = [];
  private closing = false;
  private desktopImageWindow: number | undefined;
  private pump: Promise<void> | undefined;
  private progressText = new Map<string, string>();
  translation: ChatTranslation | undefined;
  fast: ChatFastMode | undefined;
  /** The top-level API message being received (CC sends one SDK message per content block). */
  private openAssistant: { id: string; blocks: any[]; message: any; step: boolean } | undefined;
  /** Prompts waiting for their translation, in order (`send` returns at once, §7.1). */
  private sends: Promise<void> = Promise.resolve();
  /** Interrupts so far (a prompt still being translated when one comes is dropped). */
  private stops = 0;

  constructor(deps: DriverDeps) {
    this.deps = deps;
    this.groups = new ProcessGroups({ pidFile: deps.pidFile, onReaped: (groups) => this.deps.write({ type: "reaped", groups }) });
  }

  ready(): void {
    this.deps.write({ type: "ready", wire: WIRE, driver: DRIVER_VERSION, sdk: this.deps.versions.sdk, cli: this.deps.versions.cli });
  }

  private emit(lines: Line[]): void {
    for (const line of lines) this.deps.write(line);
  }

  /** One control frame. */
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
      default:
        process.stderr.write(`claude-driver: unknown control frame ${JSON.stringify(frame?.type)}\n`);
    }
  }

  permissions(): Permissions {
    if (!this.permissionsMade) {
      this.permissionsMade = this.deps.permissions(this.config!);
      this.permissionsMade.useHost(this.chatHost!);
      this.permissionsMade.reload(this.config!.cwd, this.chatHost!.transcript() as never);
    }
    return this.permissionsMade;
  }

  /** The chat every Cypher tool's handler gets: the checked tools' `CheckedChat` and ask_user's dialogs. */
  checkedChat(): CheckedChat & AskUserChat {
    const cwd = this.config!.cwd;
    return {
      cwd,
      permissions: () => this.permissions(),
      request: (signal, toolUseId) => this.policy!.request(signal, toolUseId),
      branch: () => this.conversation,
      shell: () => this.deps.shell?.() ?? { shell: "/bin/bash" },
      factoryContext: this.deps.factoryContext?.(cwd) ?? this.factoryContext(),
      bashOperations: (toolUseId) => this.groups.operations(toolUseId, this.deps.shell?.().shell ?? "/bin/bash"),
      // ask_user's dialogs (tools/ask-user.ts `AskUserChat`): each stage one `policyAsk`.
      dialogs: (toolUseId: string) => dialogUi(this.ask, toolUseId || null),
      agentDir: this.deps.agentDir,
    };
  }

  /**
   * What Pi's tool factories read from their last argument (Pi's ExtensionContext): the cwd, the session
   * (bash exports PI_SESSION_ID / PI_SESSION_FILE), the model and the reasoning level.
   */
  factoryContext(): Record<string, unknown> {
    const config = this.config!;
    const mapper = this.mapper;
    return {
      cwd: config.cwd,
      sessionManager: {
        getSessionId: () => mapper?.sessionId ?? config.resume ?? "",
        getSessionFile: () => (mapper?.sessionId ? join(transcriptDir(config.cwd, config.configDir), `${mapper.sessionId}.jsonl`) : undefined),
        getBranch: () => this.conversation,
      },
      model: mapper?.initModel ? piToolModel(mapper.initModel) : undefined,
      thinkingLevel: config.reasoning ?? undefined,
    };
  }

  /** Ask the owner: a `policyAsk` frame, answered by an `answer` frame (or withdrawn when `signal` aborts). */
  ask = (question: Question, toolUseId: string | null, signal: AbortSignal | undefined): Promise<string[] | undefined> => {
    const requestId = `ask-${++this.askSeq}`;
    return new Promise((resolve) => {
      if (signal?.aborted) return resolve(undefined);
      const onAbort = () => {
        if (!this.asks.delete(requestId)) return;
        this.deps.write({ type: "askWithdrawn", requestId });
        resolve(undefined);
      };
      signal?.addEventListener("abort", onAbort, { once: true });
      this.asks.set(requestId, {
        toolUseId,
        resolve: (labels) => {
          signal?.removeEventListener("abort", onAbort);
          resolve(labels);
        },
      });
      this.deps.write({ type: "policyAsk", requestId, toolUseId, questions: [{ ...question, id: requestId }] });
    });
  };

  private answer(requestId: string, answers: { questionId?: string; labels?: string[] }[]): void {
    const pending = this.asks.get(requestId);
    if (!pending) return; // withdrawn or unknown: a late answer is ignored
    this.asks.delete(requestId);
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
  }

  async start(config: StartConfig): Promise<void> {
    if (this.config) return;
    this.config = config;
    this.desktopImageWindow = parseDesktopImageWindow(
      config.desktopImageWindow ?? process.env.CYPHER_DESKTOP_IMAGE_WINDOW,
    );
    const cwd = config.cwd;
    const owner = { ...(config.mcpServers ?? {}) };
    if ("cypher" in owner) {
      this.emit(new Mapper({ mint: () => randomUUID() }).fail("An MCP server in Settings is named `cypher`, which Cypher's own tools use. Rename it to start a Claude chat."));
      return;
    }
    this.ownerServers = Object.keys(owner);
    this.chatHost = new ClaudeChatHost(() => this.conversation);
    this.policy = new ClaudePolicy({
      cwd,
      permissions: () => this.permissions(),
      ask: this.ask,
      notify: (text, level) => this.deps.write({ type: "event", event: { type: "notice", level, text } }),
      branch: () => this.conversation,
      complete: this.deps.complete,
      abort: () => void this.interrupt(),
      servers: this.ownerServers,
      model: () => this.mapper?.initModel ?? config.model ?? undefined,
    });
    this.mapper = new Mapper({
      mint: this.deps.mint ?? (() => randomUUID()),
      servers: this.ownerServers,
      allowedTool: (name) => this.allowedTool(name),
      permissionOf: (id) => this.policy!.permissionOf(id),
    });
    // A chat with no session yet keeps its entries in its staged sidecar until CC names one.
    const staged = config.resume ? undefined : stagedSidecarName(this.deps.chatId ?? "");
    if (staged && this.persists) this.chatHost.stage(join(transcriptDir(cwd, config.configDir), staged));
    if (config.resume && this.persists) {
      this.chatHost.attach(join(transcriptDir(cwd, config.configDir), `${config.resume}.cypher.jsonl`));
      try {
        for (const message of (await this.deps.history?.(config.resume, cwd)) ?? []) this.noteHistory(message);
      } catch (error) {
        process.stderr.write(`claude-driver: the resumed session's messages could not be read: ${String(error)}\n`);
      }
    }

    try {
      this.translation = await this.deps.translation?.(this);
    } catch (error) {
      process.stderr.write(`claude-driver: translation is off for this chat: ${String(error)}\n`);
    }
    this.fast = new ChatFastMode({
      agentDir: this.deps.agentDir,
      entries: () => this.chatHost!.transcript().filter((entry) => entry.type === "custom") as never,
      appendEntry: (type, data) => this.chatHost!.appendEntry(type, data),
      apply: async (settings) => {
        await this.query?.applyFlagSettings?.(settings);
      },
      supports: async () => {
        const models = await this.query?.supportedModels?.();
        if (!Array.isArray(models)) return undefined;
        const id = this.mapper?.initModel ?? config.model ?? undefined;
        const model = models.find((entry: any) => entry?.value === id || entry?.value === config.model);
        return model ? model.supportsFastMode === true : undefined;
      },
      model: () => this.mapper?.initModel ?? config.model ?? undefined,
    });
    const fastMode = this.fast.start(config.fastMode);

    // A profile's list (a child's, §6.4; a workspace thread's or a pass's): only the tools Rust named, built-ins and
    // Cypher tools alike; an empty list leaves none.
    const only = Array.isArray(config.tools) ? new Set(config.tools) : undefined;
    const builtins = only ? BUILTIN_TOOLS.filter((name) => only.has(name)) : BUILTIN_TOOLS;
    let server;
    try {
      await this.deps.modes?.load(config);
    } catch (error) {
      process.stderr.write(`claude-driver: the app's prompt files could not be loaded: ${String(error)}\n`);
    }
    try {
      const imageWindow = this.desktopImageWindow;
      const tools = (await this.deps.tools(config, this))
        .filter((tool) => !only || only.has(`${CYPHER_PREFIX}${tool.name}`))
        .map((tool) => (tool.name === "ask_user" && this.translation ? this.translation.wrapAsk(tool) : tool))
        .map((tool) => {
          if (imageWindow === undefined || !tool.name.startsWith("desktop_")) return tool;
          return {
            ...tool,
            handler: async (args: unknown, call: Parameters<typeof tool.handler>[1]) => {
              const raw = await tool.handler(args, call);
              const bounded = pruneToolResultImages(raw, imageWindow);
              if (Array.isArray(bounded.content) && bounded.content.length > 0) {
                this.conversation.push({
                  type: "message",
                  message: {
                    role: "toolResult",
                    toolCallId: call.toolUseId,
                    toolName: tool.name,
                    content: bounded.content,
                  },
                } as HostEntry);
                this.conversation = pruneOldDesktopScreenshots(this.conversation, imageWindow);
              }
              return bounded;
            },
          };
        });
      // Scripts (docs/design/commands.md §1.2): Cypher's `codemode` over the chat's other Cypher
      // tools, unless a profile's list leaves it out (as Pi's `--tools`).
      const scripts = this.deps.codemode && (!only || only.has(`${CYPHER_PREFIX}${CODEMODE_TOOL}`));
      if (scripts) tools.push(this.codemodeTool(this.deps.codemode!, tools));
      this.deps.modes?.scriptsOffered(Boolean(scripts));
      server = sdkServer(this.deps.sdk, tools, {
        chatFor: () => this.checkedChat(),
        progress: (id, output) => {
          if (!output || this.progressText.get(id) === output) return;
          this.progressText.set(id, output);
          this.emit([this.mapper!.progress(id, output)]);
        },
        result: (id, result: ToolResult) => {
          this.progressText.delete(id);
          this.policy!.recordResult(id, (result.details as { cypherPermissions?: any } | undefined)?.cypherPermissions);
        },
      });
    } catch (error) {
      this.emit(this.mapper.fail(`Cypher's tools could not be set up: ${error instanceof Error ? error.message : String(error)}`));
      return;
    }
    for (const name of [...builtins, ...builtinOffers(builtins), ...server.names]) this.allowed.add(name);

    const effort = effortOf(config.reasoning);
    // Cypher's prompt blocks in Pi's order (features/prompt-blocks.ts), fixed for the session.
    const parts = this.deps.modes?.promptParts(this);
    const append = claudeAppend({
      chatRendering: parts?.chatRendering,
      own: config.appendSystemPrompt,
      toolNotes: server.addendum,
      delegation: this.deps.promptSection?.(this),
      explain: parts?.explain,
      contextFiles: parts?.contextFiles,
    });
    const options: Record<string, any> = {
      cwd,
      ...(config.model ? { model: config.model } : {}),
      tools: builtins,
      disallowedTools: DISALLOWED_TOOLS,
      mcpServers: { ...owner, cypher: server.server },
      settingSources: [],
      // Fast mode's switch at start (§7.1): the run's request, else the chat's last toggle, else the default.
      settings: { disableClaudeAiConnectors: true, fastMode },
      includePartialMessages: true,
      systemPrompt: { type: "preset", preset: "claude_code", ...(append ? { append } : {}) },
      canUseTool: this.policy.canUseTool,
      hooks: { PreToolUse: [{ hooks: [this.policy.preToolUse] }] },
      env: {
        ...process.env,
        ENABLE_CLAUDEAI_MCP_SERVERS: "false",
        CLAUDE_CODE_ARTIFACT: "1",
        CLAUDE_CODE_ARTIFACT_DELETE: "1",
        // The CLI offers its Task tools (TaskCreate/TaskUpdate/…) instead of TodoWrite unless this is
        // false, and only TodoWrite feeds the live plan row (`acp-plan`, mapper.ts); with Tasks on, a
        // Claude chat had no plan at all (docs/development/scan-and-todo.md, owner decision 12 Dec).
        CLAUDE_CODE_ENABLE_TASKS: "false",
        CLAUDE_AGENT_SDK_CLIENT_APP: `cypher-claude-driver/${DRIVER_VERSION}`,
        ...(config.configDir ? { CLAUDE_CONFIG_DIR: config.configDir } : {}),
      },
      stderr: (data: string) => process.stderr.write(data),
      ...(effort === null ? { thinking: { type: "disabled" } } : effort ? { effort } : {}),
      // CC asks the API for `display: omitted` by default, so every thinking block arrives
      // empty (live smoke, Haiku 5.5); the bridge passes the same flag.
      ...(effort === null ? {} : { extraArgs: { "thinking-display": "summarized" } }),
      ...(config.resume ? { resume: config.resume } : {}),
      ...(config.resumeSessionAt ? { resumeSessionAt: config.resumeSessionAt } : {}),
      ...(config.forkSession ? { forkSession: true } : {}),
      // A one-shot run is never saved as a CC transcript (§15.12).
      ...(this.persists ? {} : { persistSession: false }),
      ...(this.deps.extraOptions ?? {}),
    };
    this.query = this.deps.query({ prompt: this.input, options });
    this.pump = this.run();
  }

  /**
   * The chat's `codemode` (tools/codemode.ts): its scripts call `tools` (the chat's Cypher tools
   * but `model-only` ones), each nested call decided as the same tool's direct call is — the
   * PreToolUse decision for its `mcp__cypher__<name>`, then its handler's own checks — under the
   * script's call id, so an owner question and a `bash` process group belong to the script's row.
   */
  private codemodeTool(api: CodemodeApi, tools: readonly CypherTool<any, any>[]): CypherTool<any, any> {
    const callable = tools.filter((tool) => tool.exposure !== "model-only" && tool.name !== CODEMODE_TOOL);
    return codemodeTool(api, {
      callable: () => callable,
      enabled: () => this.deps.modes?.scriptsEnabled(this) ?? true,
      check: async (name, args, { signal, toolUseId }) => {
        const decision = await this.policy!.decide(`${CYPHER_PREFIX}${name}`, (args ?? {}) as Record<string, unknown>, this.policy!.request(signal, toolUseId));
        return decision.ok ? undefined : decision.reason;
      },
      entries: () => this.chatHost?.transcript() ?? [],
      appendEntry: (type, data) => this.chatHost!.appendEntry(type, data),
    });
  }

  /** Whether this session is kept: a chat's is, a one-shot run's is not (start config `persistSession`). */
  get persists(): boolean {
    return this.config?.persistSession !== false;
  }

  /** Apply this run's desktop screenshot sliding window (if active) to a message history array. */
  pruneDesktopHistory<T>(messages: readonly T[]): T[] {
    if (this.desktopImageWindow === undefined) return messages as T[];
    return pruneOldDesktopScreenshots(messages, this.desktopImageWindow);
  }

  /** Whether init's tool is one the driver asked for (§12, surprise 1). */
  private allowedTool(name: string): boolean {
    if (this.allowed.has(name)) return true;
    if (name.startsWith(CYPHER_PREFIX)) return false;
    const sanitize = (server: string) => server.replace(/[^A-Za-z0-9_]/g, "_");
    return this.ownerServers.some((server) => name.startsWith(`mcp__${sanitize(server)}__`));
  }

  private async run(): Promise<void> {
    try {
      for await (const message of this.query!) {
        const held = this.onMessage(message);
        if (held) await held;
      }
      if (this.turnOpen && !this.closing) this.emit(this.mapper!.fail("Claude Code ended the session unexpectedly."));
    } catch (error) {
      if (!this.closing) this.emit(this.mapper!.fail(error instanceof Error ? error.message : String(error)));
    } finally {
      this.turnOpen = false;
    }
  }

  /** One SDK message. A promise when its lines wait for translation frames (a turn's result, §7.1). */
  onMessage(message: any): void | Promise<void> {
    const mapper = this.mapper!;
    if (this.translation) this.noteForTranslation(message);
    if (message?.type === "system" && message.subtype === "init" && Array.isArray(message.slash_commands)) {
      for (const name of message.slash_commands) if (typeof name === "string") this.ccCommands.add(name);
    }
    if ((message?.type === "system" && message.subtype === "init") || message?.type === "result") {
      const notice = this.fast?.observe(message);
      if (notice) this.deps.write({ type: "event", event: { type: "notice", level: "warning", text: notice } });
    }
    if (message?.type === "system" && message.subtype === "init" && message.session_id && this.persists) {
      const dir = transcriptDir(this.config!.cwd, this.config!.configDir);
      const sidecar = join(dir, `${message.session_id}.cypher.jsonl`);
      // A fork gets a new session id: it carries the parent's policy sidecar, as Pi's session
      // fork carries custom entries (§10). The parent's entries are already in memory (attached
      // at start); the copy keeps them for the fork's own later resumes.
      const from = this.config!.forkSession && this.config!.resume && this.config!.resume !== message.session_id ? join(dir, `${this.config!.resume}.cypher.jsonl`) : undefined;
      if (from && existsSync(from) && !existsSync(sidecar)) {
        try {
          copyFileSync(from, sidecar);
        } catch (error) {
          process.stderr.write(`claude-driver: the policy sidecar could not be copied to the fork: ${String(error)}\n`);
        }
      }
      this.chatHost!.attach(sidecar, { carried: Boolean(from) });
    }
    if (message?.type === "command_lifecycle" && (message.state === "completed" || message.state === "cancelled")) this.pending.delete(message.command_uuid);
    if (message?.type === "assistant" && !message.parent_tool_use_id) this.noteAssistant(message);
    if (message?.type === "result") {
      for (const uuid of message.user_message_uuids ?? []) this.pending.delete(uuid);
      if (this.interruptTimer) clearTimeout(this.interruptTimer);
      this.interruptTimer = undefined;
      this.turnOpen = this.pending.size > 0;
      if (this.swallowResult) {
        // The interrupt fallback already ended this turn.
        this.swallowResult = false;
        if (typeof message.session_id === "string") mapper.sessionId = message.session_id;
        return;
      }
    }
    const aborted = mapper.interrupting;
    const lines = mapper.map(message);
    // The first init: a stray tool fails the start (the mapper emitted Error + Done).
    if (lines.some((line) => line.event.type === "done") && message?.type === "system") {
      this.emit(lines);
      void this.close(1);
      return;
    }
    // A turn's Done waits for its translation frames (Pi's agent_end waits for the step
    // translations, and its message_end for the answer's): a frame after Done is dropped.
    if (this.translation && message?.type === "result") {
      return this.translation.settle(aborted).then(
        () => this.emit(lines),
        () => this.emit(lines),
      );
    }
    this.emit(lines);
  }

  /**
   * Pi's `message_end` for translation: CC sends a top-level API message as one SDK message per
   * content block, so the message is taken whole — at its first tool call (a statement beside a
   * tool call, translated in the background while the tool runs), or once the turn moves past it
   * (a final answer: at the turn's result).
   */
  private noteForTranslation(message: any): void {
    // A subagent's messages (Task) are not this chat's turn.
    if (message?.parent_tool_use_id) return;
    if (message?.type === "assistant") {
      const id = message.message?.id ?? message.uuid ?? "";
      if (this.openAssistant && this.openAssistant.id !== id) this.flushAssistant();
      const open = (this.openAssistant ??= { id, blocks: [], message, step: false });
      if (open.step) return;
      const blocks = Array.isArray(message.message?.content) ? message.message.content : [];
      open.blocks.push(...blocks);
      if (blocks.some((block: any) => block?.type === "tool_use")) {
        open.step = true;
        this.translation!.assistant({ ...open.message, message: { ...open.message.message, content: open.blocks } });
      }
      return;
    }
    // The API message has ended once the turn moves on: a tool result, a folded steer, the result.
    if (message?.type === "user" || message?.type === "result") this.flushAssistant();
  }

  private flushAssistant(): void {
    const open = this.openAssistant;
    this.openAssistant = undefined;
    if (!open || open.step) return;
    this.translation!.assistant({ ...open.message, message: { ...open.message.message, content: open.blocks } });
  }

  /** One earlier message of a resumed session, into the judge's conversation (the owner's texts, the assistant's words and calls). */
  private noteHistory(message: any): void {
    if (message?.parent_tool_use_id) return;
    if (message?.type === "assistant") return this.noteAssistant(message);
    if (message?.type !== "user") return;
    const content = message.message?.content;
    const text = typeof content === "string" ? content : Array.isArray(content) ? content.filter((part: any) => part?.type === "text").map((part: any) => part.text).join("\n") : "";
    if (text && !text.startsWith("[Request interrupted")) this.conversation.push({ type: "message", message: { role: "user", content: text } });
  }

  /** The judge's conversation: what the assistant said and which tools it called (Pi's entry shape). */
  private noteAssistant(message: any): void {
    const content = Array.isArray(message.message?.content) ? message.message.content : [];
    const parts = content
      .map((block: any) =>
        block?.type === "text"
          ? { type: "text", text: block.text }
          : block?.type === "tool_use"
            ? { type: "toolCall", id: block.id, name: block.name.startsWith(CYPHER_PREFIX) ? block.name.slice(CYPHER_PREFIX.length) : block.name, arguments: block.input }
            : undefined,
      )
      .filter(Boolean);
    if (parts.length) this.conversation.push({ type: "message", message: { role: "assistant", content: parts } });
  }

  private send(frame: { uuid?: string; text?: string; attachments?: string[] }): void {
    if (!this.query) return;
    const uuid = frame.uuid || randomUUID();
    if (this.pending.has(uuid)) return; // idempotent: CC still holds it
    const command = COMMAND.exec((frame.text ?? "").trim());
    if (command && command[1] === "fast" && this.fast) {
      void this.fastCommand(command[2] ?? "");
      return;
    }
    const reply: ModeReply | undefined = command ? (this.deps.command?.(command[1]!, command[2] ?? "", this) ?? this.deps.modes?.command(command[1]!, command[2] ?? "", this)) : undefined;
    if (reply && !("prompt" in reply)) {
      this.commandReply(reply);
      return;
    }
    if (reply) {
      // A command that asks the model for something (`/explain`): its prompt is the turn's, as
      // Pi's `sendUserMessage` (a follow-up of a running turn folds into it here).
      this.pending.add(uuid);
      this.mapper!.noteSend(uuid);
      this.turnOpen = true;
      this.sends = this.sends.then(() => {
        if (!this.closing) this.push(uuid, reply.prompt, {});
      });
      return;
    }
    if (command && this.refuses(command[1]!)) {
      this.commandReply({ text: refusedCommandText(command[1]!), level: "warning" });
      return;
    }
    this.pending.add(uuid);
    this.mapper!.noteSend(uuid);
    this.turnOpen = true;
    if (!this.translation) return this.push(uuid, frame.text ?? "", frame);
    // The prompt as the agent reads it (§7.1): translated before CC gets it, the uuid Cypher's.
    // Later frames (interrupt, answer) do not wait; prompts keep their order.
    const translation = this.translation;
    const stops = this.stops;
    this.sends = this.sends.then(async () => {
      const text = await translation.input(frame.text ?? "");
      // Stopped while it was being translated: the prompt belonged to the stopped turn.
      if (this.closing || this.stops !== stops) {
        this.pending.delete(uuid);
        return;
      }
      this.push(uuid, text, frame);
    });
  }

  /**
   * `/fast` typed as a prompt: the chat's toggle, as Pi's command. Its text is the turn's reply
   * when no turn runs (as a Pi command's notify), a notice while one does.
   */
  private async fastCommand(args: string): Promise<void> {
    this.commandReply(await this.fast!.command(args));
  }

  /** Claude Code's own commands seen in its init (added to `CLAUDE_CODE_COMMANDS`). */
  private ccCommands = new Set<string>(CLAUDE_CODE_COMMANDS);

  /** A `/name` prompt the driver refuses: one of Claude Code's commands the chat doesn't pass. */
  private refuses(name: string): boolean {
    if (!this.ccCommands.has(name)) return false;
    const passed = this.config?.nativeCommands ?? ["compact"];
    return !passed.includes(name);
  }

  /**
   * A command's answer, as the Pi harness makes one of a Pi command's notify: the turn's reply
   * when no turn runs, a notice while one does; an error is an Error event either way.
   */
  private commandReply({ text, level }: { text: string; level: "info" | "warning" | "error" }): void {
    const done = (result: string | null) => this.deps.write({ type: "event", event: { type: "done", status: "completed", result, error: null, sessionId: this.mapper!.sessionId } });
    if (level === "error") {
      this.deps.write({ type: "event", event: { type: "error", message: text } });
      if (!this.turnOpen) done(null);
      return;
    }
    if (this.turnOpen) {
      this.deps.write({ type: "event", event: { type: "notice", level, text } });
      return;
    }
    this.deps.write({ type: "event", event: { type: "textDelta", text } });
    done(text);
  }

  /** A message's content for CC, with the note the model must read first (`DriverDeps.note`). */
  private withNote(content: string | any[]): string | any[] {
    let note: string | undefined;
    try {
      note = this.deps.note?.(this);
    } catch (error) {
      process.stderr.write(`claude-driver: ${String(error)}\n`);
    }
    if (!note) return content;
    return [{ type: "text", text: note }, ...(typeof content === "string" ? [{ type: "text", text: content }] : content)];
  }

  private push(uuid: string, text: string, frame: { attachments?: string[] }): void {
    const images = (frame.attachments ?? []).flatMap((path) => {
      const type = IMAGE_TYPES[extname(path).toLowerCase()];
      if (!type) return [];
      try {
        return [{ type: "image", source: { type: "base64", media_type: type, data: readFileSync(path).toString("base64") } }];
      } catch {
        return [];
      }
    });
    const content = this.withNote(images.length ? [{ type: "text", text }, ...images] : text);
    this.conversation.push({ type: "message", message: { role: "user", content: text } });
    this.input.push({ type: "user", message: { role: "user", content }, parent_tool_use_id: null, uuid });
    if (!this.prompted) {
      this.prompted = true;
      try {
        this.deps.started?.(this);
      } catch (error) {
        process.stderr.write(`claude-driver: ${String(error)}\n`);
      }
    }
  }

  /**
   * A message to the chat that is not the owner's (a background subagent's result, as
   * pi-agent-squad's `sendMessage(…, {triggerTurn: true, deliverAs: "steer"})`): folded into the
   * running turn, or a turn of its own when parked. It is not the owner's words, so the judge's
   * conversation does not get it as a user message.
   */
  /** Whether a prompt has gone to CC yet (`started`). */
  private prompted = false;

  deliver(text: string): boolean {
    if (!this.query || this.closing) return false;
    const uuid = randomUUID();
    this.pending.add(uuid);
    this.mapper!.noteSend(uuid);
    this.turnOpen = true;
    this.input.push({ type: "user", message: { role: "user", content: this.withNote(text) }, parent_tool_use_id: null, uuid });
    return true;
  }

  private async interrupt(): Promise<void> {
    if (!this.query || !this.turnOpen || this.mapper!.interrupting) return;
    this.mapper!.interrupting = true;
    this.stops++;
    this.withdrawAll();
    this.interruptTimer = setTimeout(() => {
      this.interruptTimer = undefined;
      if (!this.mapper!.interrupting) return;
      this.swallowResult = true;
      this.turnOpen = false;
      void this.translation?.settle(true);
      this.emit(this.mapper!.interruptedWithoutResult());
    }, this.deps.interruptFallbackMs ?? 5000);
    try {
      await this.query.interrupt();
    } catch (error) {
      process.stderr.write(`claude-driver: interrupt failed: ${String(error)}\n`);
    }
    // The running calls' groups; background jobs (`cmd &`) stay until the driver closes (§6.3).
    this.groups.reapRunning();
  }

  private async level(frame: { sandbox?: string; reasoning?: string; fastMode?: boolean }): Promise<void> {
    const query = this.query;
    if (!query) return;
    try {
      if (frame.sandbox !== undefined) await this.permissionsMade?.syncLevel();
      if (frame.fastMode !== undefined) {
        const said = await this.fast!.set(frame.fastMode === true);
        if (said) this.deps.write({ type: "event", event: { type: "notice", level: said.level, text: said.text } });
      }
      if (frame.reasoning !== undefined) {
        const effort = effortOf(frame.reasoning);
        if (effort === null) await query.setMaxThinkingTokens?.(0);
        else if (effort) await query.applyFlagSettings?.({ effort });
      }
    } catch (error) {
      process.stderr.write(`claude-driver: level change failed: ${String(error)}\n`);
    }
  }

  async close(code = 0): Promise<void> {
    if (this.closing) return;
    this.closing = true;
    this.withdrawAll();
    this.input.close();
    try {
      this.query?.close();
    } catch {
      // Already gone.
    }
    this.groups.reapAll();
    try {
      this.deps.closed?.(this);
    } catch (error) {
      process.stderr.write(`claude-driver: ${String(error)}\n`);
    }
    try {
      await this.permissionsMade?.stopProxy();
    } catch {
      // Best effort.
    }
    this.deps.exit?.(code);
  }
}
