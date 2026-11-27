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
import type { CheckedChat } from "../tools/checked-tools.ts";
import { sdkServer } from "../tools/sdk.ts";
import type { SdkApi } from "../tools/sdk.ts";
import type { CypherTool, ToolResult } from "../tools/tool.ts";
import { ClaudeChatHost, ClaudePolicy } from "./claude-host.ts";
import type { Question } from "./claude-host.ts";
import { Mapper } from "./mapper.ts";
import type { Line } from "./mapper.ts";
import { ProcessGroups } from "./pgroups.ts";
import { CYPHER_PREFIX } from "./tool-kinds.ts";

export const WIRE = { major: 1, minor: 0 };
export const DRIVER_VERSION = "0.1.0";

/** CC's built-ins a Claude chat runs (§4); everything that writes or executes is a Cypher tool. */
export const BUILTIN_TOOLS = ["Read", "Glob", "WebSearch", "WebFetch", "TodoWrite", "Artifact"];
/** What CC would add unasked, or must never run here (D3, D4). */
export const DISALLOWED_TOOLS = ["ArtifactComments", "ArtifactData", "Bash", "BashOutput", "KillShell", "Edit", "MultiEdit", "Write", "NotebookEdit", "Grep", "LS", "Agent", "Task", "ExitPlanMode", "EnterPlanMode", "Skill", "SlashCommand"];

export type StartConfig = {
  cwd: string;
  model?: string | null;
  reasoning?: string | null;
  fastMode?: boolean;
  sandbox?: string | null;
  resume?: string | null;
  resumeSessionAt?: string | null;
  forkSession?: boolean;
  configDir?: string | null;
  appendSystemPrompt?: string | null;
  mcpServers?: Record<string, unknown> | null;
  botToolsModule?: string | null;
  memoryToolsModule?: string | null;
  translation?: unknown;
};

/** What the driver needs from Query (a subset; optional methods are probed). */
export interface QueryLike extends AsyncIterable<any> {
  interrupt(): Promise<unknown>;
  close(): void;
  applyFlagSettings?(settings: Record<string, unknown>): Promise<void>;
  setMaxThinkingTokens?(tokens: number | null): Promise<void>;
  supportedCommands?(): Promise<{ name: string; description?: string }[]>;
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
}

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
  private pump: Promise<void> | undefined;
  private progressText = new Map<string, string>();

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

  /** The chat as Cypher's checked tools see it on this runtime (tools/checked-tools.ts `CheckedChat`). */
  checkedChat(): CheckedChat {
    const cwd = this.config!.cwd;
    return {
      cwd,
      permissions: () => this.permissions(),
      request: (signal, toolUseId) => this.policy!.request(signal, toolUseId),
      branch: () => this.conversation,
      shell: () => this.deps.shell?.() ?? { shell: "/bin/bash" },
      factoryContext: this.deps.factoryContext?.(cwd) ?? this.factoryContext(),
      bashOperations: (toolUseId) => this.groups.operations(toolUseId, this.deps.shell?.().shell ?? "/bin/bash"),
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
      model: mapper?.initModel ? { provider: "claude-code", id: mapper.initModel } : undefined,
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
    });
    this.mapper = new Mapper({
      mint: this.deps.mint ?? (() => randomUUID()),
      servers: this.ownerServers,
      allowedTool: (name) => this.allowedTool(name),
      permissionOf: (id) => this.policy!.permissionOf(id),
    });
    if (config.resume) {
      this.chatHost.attach(join(transcriptDir(cwd, config.configDir), `${config.resume}.cypher.jsonl`));
      try {
        for (const message of (await this.deps.history?.(config.resume, cwd)) ?? []) this.noteHistory(message);
      } catch (error) {
        process.stderr.write(`claude-driver: the resumed session's messages could not be read: ${String(error)}\n`);
      }
    }

    let server;
    try {
      const tools = await this.deps.tools(config, this);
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
    for (const name of [...BUILTIN_TOOLS, ...server.names]) this.allowed.add(name);

    const effort = effortOf(config.reasoning);
    const append = [config.appendSystemPrompt ?? "", server.addendum].filter(Boolean).join("\n\n");
    const options: Record<string, any> = {
      cwd,
      ...(config.model ? { model: config.model } : {}),
      tools: BUILTIN_TOOLS,
      disallowedTools: DISALLOWED_TOOLS,
      mcpServers: { ...owner, cypher: server.server },
      settingSources: [],
      settings: { disableClaudeAiConnectors: true, ...(config.fastMode !== undefined ? { fastMode: config.fastMode === true } : {}) },
      includePartialMessages: true,
      systemPrompt: { type: "preset", preset: "claude_code", ...(append ? { append } : {}) },
      canUseTool: this.policy.canUseTool,
      hooks: { PreToolUse: [{ hooks: [this.policy.preToolUse] }] },
      env: {
        ...process.env,
        ENABLE_CLAUDEAI_MCP_SERVERS: "false",
        CLAUDE_CODE_ARTIFACT: "1",
        CLAUDE_CODE_ARTIFACT_DELETE: "1",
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
      ...(this.deps.extraOptions ?? {}),
    };
    this.query = this.deps.query({ prompt: this.input, options });
    this.pump = this.run();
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
      for await (const message of this.query!) this.onMessage(message);
      if (this.turnOpen && !this.closing) this.emit(this.mapper!.fail("Claude Code ended the session unexpectedly."));
    } catch (error) {
      if (!this.closing) this.emit(this.mapper!.fail(error instanceof Error ? error.message : String(error)));
    } finally {
      this.turnOpen = false;
    }
  }

  onMessage(message: any): void {
    const mapper = this.mapper!;
    if (message?.type === "system" && message.subtype === "init" && message.session_id) {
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
    const lines = mapper.map(message);
    // The first init: a stray tool fails the start (the mapper emitted Error + Done).
    if (lines.some((line) => line.event.type === "done") && message?.type === "system") {
      this.emit(lines);
      void this.close(1);
      return;
    }
    this.emit(lines);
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
    this.pending.add(uuid);
    this.mapper!.noteSend(uuid);
    const text = frame.text ?? "";
    const images = (frame.attachments ?? []).flatMap((path) => {
      const type = IMAGE_TYPES[extname(path).toLowerCase()];
      if (!type) return [];
      try {
        return [{ type: "image", source: { type: "base64", media_type: type, data: readFileSync(path).toString("base64") } }];
      } catch {
        return [];
      }
    });
    const content = images.length ? [{ type: "text", text }, ...images] : text;
    this.conversation.push({ type: "message", message: { role: "user", content: text } });
    this.turnOpen = true;
    this.input.push({ type: "user", message: { role: "user", content }, parent_tool_use_id: null, uuid });
  }

  /**
   * A message to the chat that is not the owner's (a background subagent's result, as
   * pi-agent-squad's `sendMessage(…, {triggerTurn: true, deliverAs: "steer"})`): folded into the
   * running turn, or a turn of its own when parked. It is not the owner's words, so the judge's
   * conversation does not get it as a user message.
   */
  deliver(text: string): void {
    if (!this.query || this.closing) return;
    const uuid = randomUUID();
    this.pending.add(uuid);
    this.mapper!.noteSend(uuid);
    this.turnOpen = true;
    this.input.push({ type: "user", message: { role: "user", content: text }, parent_tool_use_id: null, uuid });
  }

  private async interrupt(): Promise<void> {
    if (!this.query || !this.turnOpen || this.mapper!.interrupting) return;
    this.mapper!.interrupting = true;
    this.withdrawAll();
    this.interruptTimer = setTimeout(() => {
      this.interruptTimer = undefined;
      if (!this.mapper!.interrupting) return;
      this.swallowResult = true;
      this.turnOpen = false;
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
      if (frame.fastMode !== undefined) await query.applyFlagSettings?.({ fastMode: frame.fastMode === true });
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
      await this.permissionsMade?.stopProxy();
    } catch {
      // Best effort.
    }
    this.deps.exit?.(code);
  }
}
