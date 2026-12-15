/**
 * Translation on a Claude chat: the Claude driver's adapter of the shared module
 * (features/translation.ts, docs/design/runtimes.md §7.1). The module's Pi hooks map onto the
 * driver's points:
 *
 * - `input` → before `send` pushes the `SDKUserMessage` (the uuid stays Cypher's; the
 *   `cypher-translation-input` record goes to the chat's sidecar, as Pi appends it to the
 *   session);
 * - `message_end` → each top-level `assistant` message (a final answer is translated before the
 *   turn's `result` is passed on; a statement beside a tool call in the background);
 * - `agent_end` → the turn's `result`: step translations are settled before `Done` leaves;
 * - `tool_call` / `tool_result` → around the `ask_user` handler.
 *
 * The side-band frames leave as the very `AgentEvent`s the Pi harness makes of Pi's
 * `setStatus` (`status_event` in crates/harness/src/pi/session/ui.rs, with its parse rules:
 * version, trimmed non-empty text and source, the 256 KiB snapshot cap), so the Rust Claude
 * harness passes them through unchanged and the engine folds them as for Pi.
 */
import {
  INPUT_TRANSLATION_STATUS_KEY,
  settings as translationSettings,
  settleSteps,
  transformFinalMessage,
  transformInput,
  translateAsk,
  translateAskResult,
  TRANSLATION_STATUS_KEY,
} from "../features/translation.ts";
import type { TranslationHost, TranslationModels, TranslationSettings } from "../features/translation.ts";
import type { CypherTool } from "../tools/tool.ts";
import { CLAUDE_BRIDGE } from "./models.ts";

/** The Pi harness's whole-snapshot cap (`TRANSLATION_STATUS_MAX_BYTES`, crates/harness/src/pi/wire.rs). */
export const TRANSLATION_STATUS_MAX_BYTES = 256 * 1024;

type Json = Record<string, any>;

/**
 * A status frame as the Pi harness turns it into an `AgentEvent` (`status_event`): the same
 * rules, so a frame Pi's harness would drop is dropped here too. `undefined`: no event.
 */
export function statusEvent(key: string, value: Json): Json | undefined {
  const text = JSON.stringify(value);
  if (Buffer.byteLength(text) > TRANSLATION_STATUS_MAX_BYTES) return undefined;
  const str = (field: unknown) => (typeof field === "string" ? field.trim() : undefined);
  if (key === TRANSLATION_STATUS_KEY) {
    let source: string | undefined;
    if (value.version === 2) {
      source = str(value.source);
      if (!source) return undefined;
    } else if (value.version !== 1) return undefined;
    const translated = str(value.text);
    if (!translated) return undefined;
    return { type: "translation", text: translated, ...(source ? { source } : {}) };
  }
  if (key === INPUT_TRANSLATION_STATUS_KEY) {
    if (value.version !== 1) return undefined;
    const source = str(value.source);
    const translated = str(value.text);
    if (!source || !translated) return undefined;
    return { type: "inputTranslation", source, text: translated };
  }
  return undefined;
}

/** What the adapter needs from the driver. */
export interface TranslationChat {
  /** The chat's model as this runtime names it (the start config's `model`). */
  model(): string | undefined;
  /** Wire provider id for `model()` (default: `claude-bridge`; Antigravity passes `"antigravity"`). */
  provider?: string;
  sessionId(): string | undefined;
  /** One AgentEvent onto the driver's stdout. */
  event(event: Json): void;
  /** A sidecar entry (ClaudeChatHost.appendEntry). */
  appendEntry(type: string, data: unknown): void;
  models: TranslationModels;
}

/** The module's host over a native driver chat. Always live: the driver only ever runs under Cypher. */
export function claudeTranslationHost(chat: TranslationChat): TranslationHost {
  return {
    get model() {
      const id = chat.model();
      // As Pi names this runtime's models (the settings' enabledModels, e.g. claude-bridge/<id> or antigravity/<id>).
      return id ? { provider: chat.provider ?? CLAUDE_BRIDGE, id } : undefined;
    },
    hasUI: true,
    live: true,
    sessionId: () => chat.sessionId(),
    notify: (text, level) => chat.event({ type: "notice", level: level === "warning" ? "warning" : "info", text }),
    status: (key, value) => {
      const event = statusEvent(key, value);
      if (event) chat.event(event);
    },
    appendEntry: (type, data) => chat.appendEntry(type, data),
    models: chat.models,
  };
}

/** A top-level assistant message of the SDK as Pi's `AssistantMessage` (text and tool calls). */
export function piAssistant(message: Json, stopReason?: string): Json {
  const blocks = Array.isArray(message?.message?.content) ? message.message.content : [];
  const content = blocks
    .map((block: Json) =>
      block?.type === "text"
        ? { type: "text", text: block.text }
        : block?.type === "tool_use"
          ? { type: "toolCall", id: block.id, name: block.name, arguments: block.input }
          : undefined,
    )
    .filter(Boolean);
  return { role: "assistant", content, ...(stopReason ? { stopReason } : {}) };
}

/** The translation of one Claude chat: the driver calls these at its points (header). */
export class ChatTranslation {
  private readonly host: TranslationHost;
  private readonly settings: () => TranslationSettings;
  /** The final answer's translation still running (at most one: the turn's last message). */
  private finals = new Set<Promise<unknown>>();

  constructor(chat: TranslationChat, settings: () => TranslationSettings = translationSettings) {
    this.host = claudeTranslationHost(chat);
    this.settings = settings;
  }

  /** The text CC is given for a prompt (`input`); the prompt itself when nothing changes. */
  async input(text: string): Promise<string> {
    try {
      const result = await transformInput({ text, images: [] }, this.host, this.settings());
      return result?.action === "transform" ? result.text : text;
    } catch (error) {
      process.stderr.write(`claude-driver: translation of a prompt failed: ${String(error)}\n`);
      return text;
    }
  }

  /** A whole top-level API message (`message_end`): a final answer's frames start now (the
   *  promise settles once its last frame has left), a statement beside a tool call is
   *  translated in the background (settled by `settle`). */
  assistant(message: Json): Promise<unknown> {
    const work = transformFinalMessage({ message: piAssistant(message) }, this.host, this.settings()).catch(() => undefined);
    this.finals.add(work);
    void work.finally(() => this.finals.delete(work));
    return work;
  }

  /** Before the turn's `Done` (`agent_end`): every frame of this turn has left. */
  async settle(aborted: boolean): Promise<void> {
    await Promise.all(this.finals);
    await settleSteps({ messages: aborted ? [{ role: "assistant", stopReason: "aborted", content: [] }] : [] });
  }

  /** Whether a turn has translation work that `settle` would wait for. */
  get busy(): boolean {
    return this.finals.size > 0;
  }

  /** `ask_user` with its question shown translated and its answer given in the agent's words. */
  wrapAsk<P, D>(tool: CypherTool<P, D>): CypherTool<P, D> {
    const host = this.host;
    const settings = this.settings;
    return {
      ...tool,
      async handler(args, context) {
        const input = (args ?? {}) as Json;
        const id = context.toolUseId || "";
        await translateAsk({ toolName: tool.name, toolCallId: id, input }, host, settings());
        const result = await tool.handler(input as P, context);
        const rewritten = await translateAskResult({ toolCallId: id, details: (result as Json)?.details, isError: false }, host, settings());
        return rewritten ? ({ ...result, content: rewritten.content } as typeof result) : result;
      },
    };
  }
}
