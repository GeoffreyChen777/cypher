/**
 * SDK message → driver stdout lines, as protocol/vectors/agent-events-v1.json pins them
 * (docs/design/runtimes.md §2.1). Pure apart from the state it keeps for one driver process:
 * the driver-minted `assistantMessageId` and its rotation (as crates/harness/src/pi.rs), the
 * first init, steer uuids already started, the turn's last API call (ContextUsage), rate-limit
 * notices already given, and the driver's own interrupt flag. The driver feeds it every SDK
 * message and writes whatever lines it returns; its unit test feeds it every `events[]` row.
 */
import { claudeToolCall, CYPHER_PREFIX, LIVE_PLAN_TOOL_ID } from "./tool-kinds.ts";

type Json = Record<string, any>;
export type Line = { type: "event"; event: Json };
/** How permission control treated a call (proto ToolPermission, serde form). */
export type ToolPermission = { outcome: string; scope?: string; rule?: string; purpose?: string };

export interface MapperOptions {
  /** A fresh assistant message id (uuid v4). */
  mint: () => string;
  /** The owner's MCP server names (for `Mcp {server}` decoding). */
  servers?: readonly string[];
  /** Whether init's tool `name` is one the driver asked for; a stray one fails the start (§12, surprise 1). */
  allowedTool?: (name: string) => boolean;
  /** The policy's record for a tool_use_id (ToolResult.permission). */
  permissionOf?: (toolUseId: string) => ToolPermission | undefined;
  /** Slash command descriptions (Query.supportedCommands()), by name. */
  commandDescription?: (name: string) => string | undefined;
}

const HOOK_DENIED = /^PreToolUse:\S+ hook error: ([\s\S]*)$/;
const PERMISSION_NOTE = "[permissions] ";

const event = (body: Json): Line => ({ type: "event", event: body });

/** The notice a `/compact` with nothing to compact leaves, on either runtime (cypher_proto `NOTHING_TO_COMPACT`). */
export const NOTHING_TO_COMPACT = "Nothing to compact yet";

/** How each runtime words "nothing to compact" (cypher_proto `COMPACT_REFUSALS`; protocol/vectors/notice-text-v1.json `compactRefusal`). */
const COMPACT_REFUSALS = ["Nothing to compact (session too small)", "Already compacted", "No messages to compact", "Not enough messages to compact"];

/** Whether a runtime's answer to `/compact` says there is nothing to compact (cypher_proto `is_compact_refusal`). */
export function isCompactRefusal(text: string): boolean {
  let rest = text.trim();
  for (const prefix of ["compact: ", "Error: "]) if (rest.startsWith(prefix)) rest = rest.slice(prefix.length).trimStart();
  rest = rest.trimEnd().replace(/\.+$/, "");
  return COMPACT_REFUSALS.includes(rest);
}

/** What a Claude Code local command (`/compact`) said: its synthetic reply's text, else its stderr source. */
function localCommandText(message: Json): string {
  const content = Array.isArray(message.message?.content) ? message.message.content : [];
  const text = content.filter((block: Json) => block?.type === "text" && typeof block.text === "string").map((block: Json) => block.text).join("\n");
  if (text.trim()) return text.trim();
  const source = typeof message.local_command_source === "string" ? message.local_command_source : "";
  return source.replace(/<\/?local-command-(stderr|stdout)>/g, "").trim();
}

/** A tool_result block's text: string content as is, else its text blocks joined with \n (images dropped). */
export function resultText(content: unknown): string {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content
    .filter((part) => part && part.type === "text" && typeof part.text === "string")
    .map((part) => part.text)
    .join("\n");
}

/**
 * A codemode result without its status block (`Script completed`/`Script failed`, `Wall time …`,
 * `Output:`), its first text part: the chip shows the status, the transcript keeps the script's
 * own output (the Pi harness's wire.rs `without_codemode_header`).
 */
export function withoutCodemodeHeader(content: unknown): unknown {
  if (!Array.isArray(content)) return content;
  const first = content[0];
  const text = first?.type === "text" && typeof first.text === "string" ? first.text : "";
  return (text.startsWith("Script completed\n") || text.startsWith("Script failed\n")) && text.endsWith("Output:\n") ? content.slice(1) : content;
}

/** Without the `[permissions]` notes the policy writes for the model (wire.rs without_permission_notes). */
function withoutPermissionNotes(output: string): string {
  let at = output.indexOf(PERMISSION_NOTE);
  while (at > 0 && output[at - 1] !== "\n") at = output.indexOf(PERMISSION_NOTE, at + 1);
  return at < 0 ? output : output.slice(0, at).trimEnd();
}

export class Mapper {
  /** The current assistant message id (minted by the driver). */
  current: string;
  sessionId: string | null = null;
  /** The model init reported for the session (the resolved id). */
  initModel: string | undefined;
  /** Set by the driver when it asked CC to stop the turn. */
  interrupting = false;
  /** The uuid that opened the process's first turn: its `started` is no steer. */
  firstUuid: string | undefined;
  private started = false;
  private commandsKey: string | undefined;
  private steered = new Set<string>();
  private sent = new Set<string>();
  /**
   * TodoWrite calls, shown as the live plan (LIVE_PLAN_TOOL_ID): each result only resolves that row,
   * with no output (CC's bookkeeping text is never shown), so it stops spinning once the update has
   * landed; a failed update marks it failed until the next good one. Without the result the row
   * stayed unresolved, a spinner after the turn had ended (docs/development/scan-and-todo.md).
   */
  private todoIds = new Set<string>();
  /** Cypher `codemode` calls: their result's status block is dropped (wire.rs `without_codemode_header`). */
  private scriptIds = new Set<string>();
  private messageModel: string | undefined;
  private messageOpen = false;
  private lastCall: { input: number; output: number } | undefined;
  /** The open message's token use (its `message_start` usage, its last `message_delta` output). */
  private messageUsage: { input: number; output: number } | undefined;
  private notices = new Set<string>();
  /** The last rate-limit warning's 5% step and threshold (null: none since the last re-arm). */
  private warnStep: number | null = null;
  private warnThreshold: unknown = undefined;

  private readonly options: MapperOptions;

  constructor(options: MapperOptions) {
    this.options = options;
    this.current = options.mint();
  }

  private rotate(): string {
    this.current = this.options.mint();
    return this.current;
  }

  /** The driver pushed `uuid` into CC's input (the first one opens the process's first turn). */
  noteSend(uuid: string): void {
    this.firstUuid ??= uuid;
    this.sent.add(uuid);
  }

  /** Every line one SDK message gives. */
  map(message: Json): Line[] {
    switch (message?.type) {
      case "system":
        return this.system(message);
      case "stream_event":
        return message.parent_tool_use_id ? [] : this.stream(message.event ?? {});
      case "assistant":
        return message.parent_tool_use_id ? [] : this.assistant(message);
      case "user":
        return message.parent_tool_use_id || message.isReplay ? [] : this.user(message);
      case "command_lifecycle":
        return message.state === "started" ? this.steer(message.command_uuid) : [];
      case "result":
        return this.result(message);
      case "rate_limit_event":
        return this.rateLimit(message.rate_limit_info ?? {});
      default:
        return [];
    }
  }

  /** A Cypher tool's progress on the side channel (accumulated output so far). */
  progress(toolUseId: string, output: string): Line {
    return event({ type: "toolProgress", id: toolUseId, output });
  }

  /** The turn failed outside an SDK result (stream error, CC exit, a stray tool at start). */
  fail(message: string): Line[] {
    this.interrupting = false;
    this.lastCall = undefined;
    return [event({ type: "error", message }), event({ type: "done", status: "errored", result: null, error: message, sessionId: this.sessionId })];
  }

  /** The driver interrupted and no result came in time (5 s): the turn ends interrupted anyway. */
  interruptedWithoutResult(): Line[] {
    this.interrupting = false;
    this.lastCall = undefined;
    return [event({ type: "done", status: "interrupted", result: null, error: null, sessionId: this.sessionId })];
  }

  private system(message: Json): Line[] {
    // A compaction also marks the goal contract stale (docs/design/commands.md §3.7).
    if (message.subtype === "compact_boundary")
      return [event({ type: "notice", level: "info", text: "Context compacted" }), event({ type: "compacted", auto: message.compact_metadata?.trigger !== "manual" })];
    if (message.subtype !== "init") return [];
    if (typeof message.model === "string") this.initModel = message.model;
    if (typeof message.session_id === "string") this.sessionId = message.session_id;
    const lines: Line[] = [];
    const tools: string[] = Array.isArray(message.tools) ? message.tools : [];
    if (!this.started) {
      this.started = true;
      const stray = tools.filter((name) => this.options.allowedTool && !this.options.allowedTool(name));
      if (stray.length) return this.fail(`Claude Code offered tools Cypher did not ask for: ${stray.join(", ")}. The session was not started.`);
      lines.push(
        event({
          type: "sessionStarted",
          harness: "claude-code",
          model: message.model ?? "",
          tools: tools.map((name) => (name.startsWith(CYPHER_PREFIX) ? name.slice(CYPHER_PREFIX.length) : name)),
          cwd: message.cwd ?? "",
          sessionId: message.session_id ?? "",
          assistantMessageId: this.current,
        }),
      );
    }
    const commands: string[] = Array.isArray(message.slash_commands) ? message.slash_commands : [];
    const key = JSON.stringify(commands);
    if (key !== this.commandsKey) {
      this.commandsKey = key;
      lines.push(event({ type: "availableCommands", commands: commands.map((name) => ({ name, description: this.options.commandDescription?.(name) ?? "" })) }));
    }
    return lines;
  }

  private stream(ev: Json): Line[] {
    switch (ev.type) {
      case "message_start": {
        this.messageOpen = true;
        this.messageModel = ev.message?.model ?? this.messageModel;
        const usage = ev.message?.usage;
        if (usage) {
          const input = (usage.input_tokens ?? 0) + (usage.cache_read_input_tokens ?? 0) + (usage.cache_creation_input_tokens ?? 0);
          this.lastCall = { input, output: usage.output_tokens ?? 0 };
          this.messageUsage = { ...this.lastCall };
        } else {
          this.messageUsage = undefined;
        }
        return [];
      }
      case "message_delta":
        if (this.lastCall && typeof ev.usage?.output_tokens === "number") this.lastCall.output = ev.usage.output_tokens;
        if (this.messageUsage && typeof ev.usage?.output_tokens === "number") this.messageUsage.output = ev.usage.output_tokens;
        return [];
      case "content_block_delta": {
        const delta = ev.delta ?? {};
        if (delta.type === "text_delta" && delta.text) return [event({ type: "textDelta", text: delta.text })];
        if (delta.type === "thinking_delta" && delta.thinking) return [event({ type: "reasoningDelta", text: delta.thinking })];
        return [];
      }
      case "message_stop": {
        if (!this.messageOpen) return [];
        this.messageOpen = false;
        const model = this.messageModel;
        const usage = this.messageUsage;
        const line = event({
          type: "assistantMessageCompleted",
          assistantMessageId: this.current,
          ...(model ? { model: { model, ...(this.initModel && model !== this.initModel ? { requested: this.initModel } : {}) } } : {}),
          // The message's tokens, for a goal's token budget (docs/design/commands.md §3.1).
          ...(usage ? { usage: { totalTokens: usage.input + usage.output } } : {}),
        });
        this.messageModel = undefined;
        this.messageUsage = undefined;
        this.rotate();
        return [line];
      }
      default:
        return [];
    }
  }

  private assistant(message: Json): Line[] {
    // A Claude Code command that ran locally and failed (`/compact` on a chat with nothing to
    // compact): its synthetic reply never streams, so say it as a notice, never as an empty turn.
    if (message.local_command_run && message.local_command_outcome?.kind === "failed") {
      const text = localCommandText(message);
      if (isCompactRefusal(text)) return [event({ type: "notice", level: "info", text: NOTHING_TO_COMPACT })];
      return text ? [event({ type: "notice", level: "warning", text })] : [];
    }
    this.messageOpen = true;
    if (typeof message.message?.model === "string") this.messageModel = message.message.model;
    const content = Array.isArray(message.message?.content) ? message.message.content : [];
    const lines: Line[] = [];
    for (const block of content) {
      if (block?.type !== "tool_use") continue;
      const { id, call } = claudeToolCall(block.id, block.name, block.input, this.options.servers ?? []);
      if (id === LIVE_PLAN_TOOL_ID) this.todoIds.add(block.id);
      if (block.name === `${CYPHER_PREFIX}codemode`) this.scriptIds.add(block.id);
      lines.push(event({ type: "toolCall", id, call }));
    }
    return lines;
  }

  private user(message: Json): Line[] {
    const content = message.message?.content;
    if (!Array.isArray(content)) return [];
    const lines: Line[] = [];
    for (const block of content) {
      if (block?.type !== "tool_result") continue;
      const id = block.tool_use_id;
      const isError = block.is_error === true;
      if (this.todoIds.has(id)) {
        lines.push(event({ type: "toolResult", id: LIVE_PLAN_TOOL_ID, isError }));
        continue;
      }
      let output = resultText(this.scriptIds.has(id) ? withoutCodemodeHeader(block.content) : block.content);
      let permission = this.options.permissionOf?.(id);
      const denied = isError ? HOOK_DENIED.exec(output) : null;
      if (denied) {
        output = denied[1];
        permission ??= { outcome: "denied", scope: "rule" };
      }
      if (permission) output = withoutPermissionNotes(output);
      lines.push(event({ type: "toolResult", id, isError, output, ...(permission ? { permission } : {}) }));
    }
    return lines;
  }

  private steer(uuid: string | undefined): Line[] {
    if (!uuid || uuid === this.firstUuid || this.steered.has(uuid)) return [];
    this.steered.add(uuid);
    const prev = this.current;
    return [event({ type: "steered", assistantMessageId: prev, nextAssistantMessageId: this.rotate() })];
  }

  private result(message: Json): Line[] {
    if (typeof message.session_id === "string") this.sessionId = message.session_id;
    const lines: Line[] = [];
    // Defensive: a folded uuid that never got its `started` still gets its Steered, so the engine retires it.
    for (const uuid of Array.isArray(message.user_message_uuids) ? message.user_message_uuids : []) if (this.sent.has(uuid)) lines.push(...this.steer(uuid));
    const usage = message.usage;
    if (usage) {
      const input = (usage.input_tokens ?? 0) + (usage.cache_read_input_tokens ?? 0) + (usage.cache_creation_input_tokens ?? 0);
      lines.push(event({ type: "usage", inputTokens: input, outputTokens: usage.output_tokens ?? 0 }));
      const last = this.lastCall ?? { input, output: usage.output_tokens ?? 0 };
      const models = message.modelUsage ?? {};
      const size = (this.initModel && models[this.initModel]?.contextWindow) ?? (Object.values(models)[0] as Json | undefined)?.contextWindow;
      if (typeof size === "number" && size > 0) lines.push(event({ type: "contextUsage", used: last.input + last.output, size }));
    }
    const interrupted = this.interrupting;
    this.interrupting = false;
    this.lastCall = undefined;
    const sessionId = this.sessionId;
    if (message.subtype === "success" && message.is_error !== true) {
      lines.push(event({ type: "done", status: "completed", result: typeof message.result === "string" ? message.result : null, error: null, sessionId }));
    } else if (interrupted) {
      lines.push(event({ type: "done", status: "interrupted", result: null, error: null, sessionId }));
    } else {
      const errors: string[] = Array.isArray(message.errors) ? message.errors.filter((text: unknown) => typeof text === "string") : [];
      const text = errors.join("\n") || (typeof message.result === "string" && message.result) || `Claude Code ended the turn with ${message.subtype ?? "an error"}.`;
      lines.push(event({ type: "error", message: text }), event({ type: "done", status: "errored", result: null, error: text, sessionId }));
    }
    return lines;
  }

  /**
   * Claude Code's `rate_limit_event`, told as the retired pi-claude-bridge told it (its
   * src/index.ts `rate_limit_event` branch, Runtime 1.5.2.6): the same texts, so every client
   * compacts a native chat's notice exactly as it compacted a bridge chat's (`compact_notice`, protocol/vectors/notice-text-v1.json:
   * "Claude rate limit warning: 93% used (seven_day)" shows as "Claude: 93% of weekly limit"),
   * and the same rhythm: a warning again only once usage rises past a new 5% step or the
   * threshold changes; `allowed` (the window reset) and a rejection re-arm it.
   */
  private rateLimit(info: Json): Line[] {
    if (info.status === "allowed") {
      this.warnStep = null;
      this.warnThreshold = undefined;
      return [];
    }
    if (info.status === "rejected") {
      this.warnStep = null;
      this.warnThreshold = undefined;
      // resetsAt is Unix seconds.
      const resetsAt = info.resetsAt ? new Date(info.resetsAt * 1000).toLocaleTimeString() : undefined;
      const text = info.isUsingOverage
        ? `Claude subscription rate limit reached (${info.rateLimitType ?? "unknown"}) — requests are now billed to Extra Usage${resetsAt ? ` until ${resetsAt}` : ""}`
        : `Claude subscription rate limit reached (${info.rateLimitType ?? "unknown"}) — resets at ${resetsAt ?? "unknown"}`;
      // One per rejection, not one per request of it.
      if (this.notices.has(text)) return [];
      this.notices.add(text);
      return [event({ type: "notice", level: "warning", text })];
    }
    if (info.status !== "allowed_warning") return [];
    // utilization is a fraction (0..1).
    const percent = Math.round((info.utilization ?? 0) * 100);
    const step = Math.floor(percent / 5);
    const rose = this.warnStep === null || step > this.warnStep;
    if (!rose && info.surpassedThreshold === this.warnThreshold) return [];
    this.warnStep = step;
    this.warnThreshold = info.surpassedThreshold;
    return [event({ type: "notice", level: "warning", text: `Claude rate limit warning: ${percent}% used (${info.rateLimitType ?? ""})` })];
  }
}
