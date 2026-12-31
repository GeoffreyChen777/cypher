/**
 * ACP (agy → driver) → the driver's stdout lines: the same JSONL wire as the Claude driver
 * (protocol/vectors/agent-events-v1.json) plus docs/design/antigravity.md §4's additions.
 * Pinned by protocol/vectors/agy-acp-v1.json (`updates`, `turns`; the mapping table is §3).
 *
 * The mapper holds a turn's state (its text, the tool calls already shown, the steer in flight)
 * and nothing about processes; the driver (driver.ts) feeds it ACP messages in arrival order.
 */
import { HIDDEN_TOOLS, agyDenyUnwrap, agyToolRow } from "./tool-kinds.ts";
import { LIVE_PLAN_TOOL_ID } from "../claude-driver/tool-kinds.ts";
import { CODEMODE_TOOL } from "../tools/codemode.ts";

type Json = Record<string, any>;
export type Line = Record<string, unknown>;
export type ToolPermission = { outcome: string; scope?: string; rule?: string; purpose?: string };

const event = (body: Json): Line => ({ type: "event", event: body });

/** agy's prefix on a hook-denied call's output (verified probe 2). */
export const HOOK_DENY_PREFIX = "tool call denied by pre-tool hook: ";
/** How much of a tool's output a result carries (Pi's bash/read cap: the last 50 KB). */
export const OUTPUT_CAP = 50 * 1024;

/** The commands of Cypher's shared table that agy implements, in the table's order (commands-v1.json; commands.ts `shared`). */
export { AGY_SHARED_COMMANDS } from "./commands.ts";
import { AGY_SHARED_COMMANDS } from "./commands.ts";

export interface MapperOptions {
  mint: () => string;
  /** The owner's MCP servers' names (their tools' `mcp_<server>_` prefix). */
  servers?: readonly string[];
  /** What the policy recorded for a call (ToolResult.permission). */
  permissionOf?: (toolCallId: string) => ToolPermission | undefined;
}

function capped(text: string): string {
  if (Buffer.byteLength(text) <= OUTPUT_CAP) return text;
  const tail = Buffer.from(text).subarray(-OUTPUT_CAP).toString("utf8");
  return `[output truncated to the last ${OUTPUT_CAP / 1024} KB]\n${tail}`;
}

/** A command's output as Pi shows it: `exit <code>` then what agy's `Command output:` section holds (CRLF → LF). */
export function commandOutput(raw: { output?: unknown; exit_code?: unknown }): string {
  const text = String(raw.output ?? "").replace(/\r\n/g, "\n");
  const kept: string[] = [];
  for (const part of text.split("\n\n")) {
    if (/^Command exited with code -?\d+\.$/.test(part.trim())) continue;
    if (part.trim() === "No output from the command.") continue;
    kept.push(part.startsWith("Command output:\n") ? part.slice("Command output:\n".length) : part);
  }
  return capped(`exit ${raw.exit_code ?? "?"}\n${kept.join("\n\n")}`);
}

const CODEMODE_HEADER = /^Script (?:completed|failed)\nWall time [^\n]*\nOutput:(?:\n\n?|$)/;
const CODEMODE_HEADER_BLOCK = /^Script (?:completed|failed)\nWall time [^\n]*\nOutput:\n$/;

/**
 * A codemode result without its status block (`Script completed`/`Script failed`, `Wall time …`,
 * `Output:`): the chip shows the status, the transcript keeps the script's own output (mirrors
 * claude-driver/mapper.ts `withoutCodemodeHeader` and Pi harness wire.rs `without_codemode_header`).
 * Handles both multi-part `update.content` (part 0 header) and single concatenated text/`rawOutput`.
 */
export function withoutCodemodeHeader(text: string): string | null {
  const stripped = text.replace(CODEMODE_HEADER, "");
  if (stripped === text) return text;
  return stripped.length ? stripped : null;
}

/** A tool_call_update's text: the command form for commands, `content[].text` otherwise, else a string rawOutput. */
function resultText(update: Json, script = false): string | null {
  const raw = update.rawOutput;
  if (raw && typeof raw === "object" && "exit_code" in raw) return commandOutput(raw);
  const texts = (Array.isArray(update.content) ? update.content : [])
    .filter((part: Json) => part?.type === "content" && part.content?.type === "text")
    .map((part: Json) => String(part.content.text));
  if (texts.length) {
    if (!script) return capped(texts.join("\n"));
    if (CODEMODE_HEADER_BLOCK.test(texts[0]!)) {
      const rest = texts.slice(1).join("\n");
      return rest ? capped(rest) : null;
    }
    const text = withoutCodemodeHeader(texts.join("\n"));
    return text ? capped(text) : null;
  }
  if (typeof raw === "string" && raw) {
    const text = script ? withoutCodemodeHeader(raw) : raw;
    return text ? capped(text) : null;
  }
  return null;
}

export class AgyMapper {
  readonly options: MapperOptions;
  sessionId: string | undefined;
  /** The current assistant message id (minted by the driver, as the Claude driver's). */
  current: string;
  private shown = new Set<string>();
  private hidden = new Set<string>();
  /**
   * Calls shown as the live plan (LIVE_PLAN_TOOL_ID): their result carries no output (never an output
   * row) and only resolves the plan row, as the mock harness's plan does (harness/src/mock/progress.rs).
   * Without it the row stays unresolved, a spinner after the turn has ended (seen live 2026-12-11).
   */
  private planCalls = new Set<string>();
  /** Cypher `codemode` calls: their result's status block is dropped (claude-driver/mapper.ts `withoutCodemodeHeader`). */
  private scriptIds = new Set<string>();
  private turnText = "";
  /** The open turn's kind: a `/compact` turn holds its context reading until its reply (vector `turns`). */
  private compacting = false;
  private heldContext: Line[] = [];
  /**
   * Whether agy's model call is streaming (antigravity.md §3, "steering"): a model call is
   * [thought][message chunks] then `usage_update`, then its tool calls (out1). A turn starts one;
   * a non-zero `usage_update` ends it; a chunk after that starts the next.
   */
  private modelBusy = false;
  /**
   * One per steer sent, oldest first: where its Steered boundary is. agy answers the interrupted
   * prompt end_turn at once while the model call in progress streams on, and reads the queued steer
   * at its NEXT model call (N1). `wait` = "end" while the call that was streaming when the steer
   * left has not ended, "next" until the next call's first output; `replied` once agy answered
   * the interrupted prompt (the Steered line goes out when both hold).
   */
  private steers: { wait: "end" | "next"; replied: boolean; crossed: boolean }[] = [];
  /** A steer already crossed in the model call now streaming (one per call, `update`). */
  private callCrossed = false;
  /** Latest agy ACP `messageId` (e.g. `"step-5"`, agy 1.5.28+) seen on chunks in the active assistant segment. */
  private segmentAgyMessageId: string | undefined;
  /**
   * Queue of agy `messageId`s snapshotted at each segment boundary (`steered` or `done`), consumed in
   * order by `Driver.completeMessage`. Snapshotting before `mapUpdate` processes the next segment's
   * first chunk guarantees a steer boundary always records the PREVIOUS segment's `messageId`.
   */
  private completedAgyMessageIds: (string | undefined)[] = [];

  constructor(options: MapperOptions) {
    this.options = options;
    this.current = options.mint();
  }

  private rotate(): string {
    this.current = this.options.mint();
    return this.current;
  }

  /** session/new, resume or fork answered: the session is Cypher's chat from here. */
  started(init: { sessionId: string; model: string; cwd: string }): Line[] {
    this.sessionId = init.sessionId;
    return [event({ type: "sessionStarted", harness: "antigravity", model: init.model, tools: [], cwd: init.cwd, sessionId: init.sessionId, assistantMessageId: this.current })];
  }

  /** A prompt leaves for agy: a new turn (`compact` when it is exactly the native /compact command). */
  beginTurn(options: { compact?: boolean } = {}): void {
    this.turnText = "";
    this.compacting = Boolean(options.compact);
    this.heldContext = [];
    this.modelBusy = true;
    this.steers = [];
    this.callCrossed = false;
    this.segmentAgyMessageId = undefined;
    this.completedAgyMessageIds = [];
  }

  /** Consume the agy ACP `messageId` snapshotted for the assistant segment ending now. */
  takeAgyMessageId(): string | undefined {
    return this.completedAgyMessageIds.shift();
  }

  /** Whether a call was shown (its id has a row) — the driver's layer-4 check reads the hook record, not this. */
  isHidden(toolCallId: string): boolean {
    return this.hidden.has(toolCallId);
  }

  /** One `session/update`'s `update`, with any steer boundary it crosses in front of it. */
  update(update: Json): Line[] {
    const kind = update?.sessionUpdate;
    const chunk = kind === "agent_message_chunk" || kind === "agent_thought_chunk";
    // `used: 0` is the session's opening reading (out1, before any model call), not a call's end.
    const callEnd = kind === "usage_update" && Boolean(update.used);
    const before: Line[] = [];
    if (this.steers.length && (chunk || callEnd)) {
      // A new model call's first output (a chunk, or the end of a call that streamed nothing): the
      // oldest waiting steer is in it, and only that one. agy reads one queued prompt per model call;
      // crossing them all at once stacked every Steered line before the first answer and glued the
      // answers into one text (audit A10: two steers, one merged markdown list).
      const steer = this.callCrossed ? undefined : this.steers.find((item) => !item.crossed && item.wait === "next");
      if (steer) {
        steer.crossed = true;
        this.callCrossed = true;
      }
      before.push(...this.crossedSteers());
    }
    const lines = this.mapUpdate(update);
    if (chunk) this.modelBusy = true;
    if (callEnd) {
      this.modelBusy = false;
      this.callCrossed = false;
      // The call that was streaming when the steer left has ended: the next call reads the steer.
      for (const steer of this.steers) if (steer.wait === "end") steer.wait = "next";
    }
    return [...before, ...lines];
  }

  /** The Steered lines of every steer whose boundary is crossed and whose interrupted prompt agy answered, in order. */
  private crossedSteers(): Line[] {
    const lines: Line[] = [];
    while (this.steers[0]?.crossed && this.steers[0].replied) {
      this.steers.shift();
      lines.push(this.steeredLine());
    }
    return lines;
  }

  private mapUpdate(update: Json): Line[] {
    switch (update?.sessionUpdate) {
      case "agent_message_chunk": {
        if (typeof update.messageId === "string" && update.messageId) this.segmentAgyMessageId = update.messageId;
        const text = update.content?.type === "text" ? String(update.content.text ?? "") : "";
        if (!text) return [];
        this.turnText += text;
        return [event({ type: "textDelta", text })];
      }
      case "agent_thought_chunk": {
        if (typeof update.messageId === "string" && update.messageId) this.segmentAgyMessageId = update.messageId;
        const text = update.content?.type === "text" ? String(update.content.text ?? "") : "";
        return text ? [event({ type: "reasoningDelta", text })] : [];
      }
      case "tool_call":
        return this.toolCall(update);
      case "tool_call_update": {
        const lines = this.toolCall(update);
        if (update.status === "completed" || update.status === "failed") lines.push(...this.toolResult(update));
        return lines;
      }
      case "usage_update": {
        if (!update.used) return [];
        const line = event({ type: "contextUsage", used: update.used, size: update.size });
        if (this.compacting) {
          this.heldContext = [line];
          return [];
        }
        return [line];
      }
      case "available_commands_update": {
        const offered = new Map<string, string>();
        for (const command of Array.isArray(update.availableCommands) ? update.availableCommands : []) offered.set(String(command?.name ?? ""), String(command?.description ?? ""));
        const commands = AGY_SHARED_COMMANDS.filter((name) => offered.has(name)).map((name) => ({ name, description: offered.get(name)!, source: "agy" }));
        return [event({ type: "availableCommands", commands })];
      }
      // Cypher titles chats itself; the config echo is the driver's own set_config_option.
      case "session_info_update":
      case "config_option_update":
      case "current_mode_update":
      case "user_message_chunk":
      // ACP's own plan update: agy 1.5.25 never sends one (its plan is the update_steps tool, recorded
      // 2026-12-11); were it to, the live plan already has one source (AGY_PLAN_TOOLS), so it stays dropped.
      case "plan":
      default:
        return [];
    }
  }

  /** The first sighting of a call: its row (agy's later pending/in_progress churn is dropped). */
  private toolCall(update: Json): Line[] {
    const id = String(update.toolCallId ?? "");
    if (!id || this.shown.has(id) || this.hidden.has(id)) return [];
    if (HIDDEN_TOOLS.has(String(update.name ?? ""))) {
      this.hidden.add(id);
      return [];
    }
    this.shown.add(id);
    const row = agyToolRow(id, String(update.name ?? ""), update.args ?? update.rawInput, this.options.servers ?? []);
    if (row.id !== id) this.planCalls.add(id);
    if (row.call.kind === "unknown" && row.call.name === CODEMODE_TOOL) this.scriptIds.add(id);
    return [event({ type: "toolCall", id: row.id, call: row.call })];
  }

  private toolResult(update: Json): Line[] {
    const id = String(update.toolCallId ?? "");
    if (this.hidden.has(id)) return [];
    if (this.planCalls.has(id)) return [event({ type: "toolResult", id: LIVE_PLAN_TOOL_ID, isError: update.status === "failed", output: null })];
    const failed = update.status === "failed";
    let output = resultText(update, this.scriptIds.has(id));
    if (failed && output?.startsWith(HOOK_DENY_PREFIX)) output = agyDenyUnwrap(output.slice(HOOK_DENY_PREFIX.length));
    const diffPart = (Array.isArray(update.content) ? update.content : []).find((part: Json) => part?.type === "diff");
    const diff = diffPart ? { path: diffPart.path, ...(typeof diffPart.oldText === "string" ? { oldText: diffPart.oldText } : {}), newText: diffPart.newText } : undefined;
    const permission = this.options.permissionOf?.(id);
    return [event({ type: "toolResult", id, isError: failed, output, ...(diff ? { diff } : {}), ...(permission ? { permission } : {}) })];
  }

  /** The prompts sent and not yet answered, oldest first (a second one mid-turn is a steer). */
  private inFlight: unknown[] = [];

  /** Whether a turn is open (a prompt is waiting for its reply). */
  get turnOpen(): boolean {
    return this.inFlight.length > 0;
  }

  /**
   * A `session/prompt` leaves with JSON-RPC id `id`. The first of a turn opens it (a `/compact`
   * turn when `compact`); one sent while another is in flight is a steer (returns true).
   */
  prompt(id: unknown, options: { compact?: boolean } = {}): boolean {
    const steer = this.inFlight.length > 0;
    if (!steer) this.beginTurn(options);
    else this.steers.push({ wait: this.modelBusy ? "end" : "next", replied: false, crossed: false });
    this.inFlight.push(id);
    return steer;
  }

  /**
   * A prompt's reply. While a later prompt is still in flight it is the steer's boundary
   * (`steered`; a cancelled one says nothing); the last one ends the turn.
   */
  reply(id: unknown, result: Json): Line[] {
    const at = this.inFlight.indexOf(id);
    if (at < 0) return [];
    this.inFlight.splice(at, 1);
    if (this.inFlight.length) return result?.stopReason === "cancelled" ? this.dropSteer() : this.steered(result);
    return this.ended(result);
  }

  /** A cancelled interrupted prompt: its steer was cancelled with it (no Steered, as before N1). */
  private dropSteer(): Line[] {
    const at = this.steers.findIndex((steer) => !steer.replied);
    if (at >= 0) this.steers.splice(at, 1);
    return this.crossedSteers();
  }

  /** A prompt's JSON-RPC error: the turn fails unless a later prompt still carries it. */
  replyError(id: unknown, message: string): Line[] {
    const at = this.inFlight.indexOf(id);
    if (at < 0) return [];
    this.inFlight.splice(at, 1);
    return this.inFlight.length ? [] : this.fail(message);
  }

  /** agy is gone (exit, interrupt fallback): no reply will come for what is in flight. */
  abandon(): void {
    this.inFlight = [];
  }

  /** A turn's token use from a prompt reply (input counts cached reads; output includes thought). */
  usage(reply: Json): Line[] {
    const usage = reply?.usage;
    if (!usage) return [];
    return [event({ type: "usage", inputTokens: (usage.inputTokens ?? 0) + (usage.cachedReadTokens ?? 0), outputTokens: usage.outputTokens ?? 0 })];
  }

  /**
   * The reply of a prompt a steer interrupted. It is not the boundary (N1): agy sends it at once and
   * streams the first answer on; the Steered line goes out at agy's next model call (`update`).
   */
  steered(reply: Json): Line[] {
    const steer = this.steers.find((item) => !item.replied);
    if (steer) steer.replied = true;
    return [...this.usage(reply), ...(steer ? this.crossedSteers() : [this.steeredLine()])];
  }

  /**
   * The boundary of an engine send that opens a turn on a parked session (agy-fixes-3): the engine
   * routes every send after a run's first through its steer ledger and retires one entry per
   * Steered line; an entry never retired is re-dispatched when the run ends (an idle reap, a
   * recycle after a Pi settings change), so an answered prompt ran twice. The Claude driver's
   * mapper sends the same line for a parked send (claude-driver/mapper.ts `steer`).
   */
  parkedSend(): Line[] {
    return [this.steeredLine()];
  }

  private steeredLine(): Line {
    // The turn's result keeps each answer its own paragraph (a reply list does not run on into the next).
    if (this.turnText && !this.turnText.endsWith("\n\n")) this.turnText += "\n\n";
    this.completedAgyMessageIds.push(this.segmentAgyMessageId);
    this.segmentAgyMessageId = undefined;
    const prev = this.current;
    return event({ type: "steered", assistantMessageId: prev, nextAssistantMessageId: this.rotate() });
  }

  /** At the turn's end, every steer agy took that has no boundary yet gets it now, before `done` (the engine retires it). */
  private remainingSteers(): Line[] {
    const lines = this.steers.filter((steer) => steer.replied).map(() => this.steeredLine());
    this.steers = [];
    return lines;
  }

  /** The reply of the turn's last prompt. */
  ended(reply: Json): Line[] {
    const stop = reply?.stopReason;
    if (stop === "cancelled") return this.interrupted();
    const lines: Line[] = [...this.remainingSteers(), ...this.usage(reply), ...this.heldContext];
    if (this.compacting) lines.push(event({ type: "notice", level: "info", text: "Context compacted" }), event({ type: "compacted", auto: false }));
    if (stop === "refusal") lines.push(event({ type: "error", message: "Antigravity refused to continue." }));
    const errored = stop === "refusal";
    const text = this.turnText;
    this.endTurn();
    lines.push(event({ type: "done", status: errored ? "errored" : "completed", result: text || null, error: errored ? "Antigravity refused to continue." : null, sessionId: this.sessionId ?? null }));
    return lines;
  }

  /** The turn stopped by session/cancel (or the interrupt's fallback). */
  interrupted(): Line[] {
    const steered = this.remainingSteers();
    this.endTurn();
    return [...steered, event({ type: "done", status: "interrupted", result: null, error: null, sessionId: this.sessionId ?? null })];
  }

  /** The turn failed outside a prompt reply (an agy error or exit). */
  fail(message: string): Line[] {
    const steered = this.remainingSteers();
    this.endTurn();
    return [...steered, event({ type: "error", message }), event({ type: "done", status: "errored", result: null, error: message, sessionId: this.sessionId ?? null })];
  }

  private endTurn(): void {
    this.completedAgyMessageIds.push(this.segmentAgyMessageId);
    this.segmentAgyMessageId = undefined;
    this.inFlight = [];
    this.turnText = "";
    this.compacting = false;
    this.heldContext = [];
    this.steers = [];
    this.modelBusy = false;
    this.rotate();
  }

  /** A Cypher tool's progress on the side channel (accumulated output so far). */
  progress(toolCallId: string, output: string): Line {
    return event({ type: "toolProgress", id: toolCallId, output });
  }
}
