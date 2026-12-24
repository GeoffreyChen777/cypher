/**
 * Cypher Pi translation extension: the Pi adapter of the shared translation
 * module (`../features/translation.ts`, docs/design/runtimes.md §7.1). Every
 * rule lives there; this file only turns Pi's `ExtensionContext` into the
 * module's `TranslationHost` and wires Pi's hooks to it, so Pi behaves exactly
 * as before the module and the Claude driver runs the same code.
 */
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import {
  settings,
  settleSteps,
  transformFinalMessage,
  transformInput,
  translateAsk,
  translateAskResult,
} from "../features/translation.ts";
import type { TranslationHost } from "../features/translation.ts";
import { piHelperModels } from "../features/claude-one-off.ts";
import { sessionEnv } from "../session-context.ts";

export * from "../features/translation.ts";

/** The module's host over Pi's context. `live` is read per event, as the
 *  extension always read the environment at the moment it published. */
export function piTranslationHost(pi: ExtensionAPI, ctx: ExtensionContext): TranslationHost {
  const env = sessionEnv();
  return {
    get model() {
      return ctx.model;
    },
    get hasUI() {
      return ctx.hasUI;
    },
    live: Boolean(env.CYPHER_ENGINE_SOCKET && env.CYPHER_CHAT_ID),
    sessionId: () => ctx.sessionManager?.getSessionId(),
    notify: (message, level) => ctx.ui.notify(message, level),
    // The side-band channel the Pi harness folds into the transcript
    // (`status_event` in crates/harness/src/pi/session/ui.rs).
    status: (key, value) => ctx.ui.setStatus(key, JSON.stringify(value)),
    appendEntry: (type, data) => pi.appendEntry(type, data),
    // Pi's registry, and a Claude-subscription translation model (`claude-bridge/<id>`) as a
    // one-off Claude Code query: Pi has no provider of its own for it (§15.14).
    get models() {
      return piHelperModels(() => ctx.modelRegistry as unknown as TranslationHost["models"]);
    },
  };
}

export default function (pi: ExtensionAPI) {
  pi.on("input", (event, ctx) => transformInput(event, piTranslationHost(pi, ctx), settings()));
  pi.on("message_end", (event, ctx) => transformFinalMessage(event, piTranslationHost(pi, ctx), settings()) as never);
  pi.on("agent_end", (event) => settleSteps(event));
  pi.on("tool_call", (event, ctx) => translateAsk(event, piTranslationHost(pi, ctx), settings()));
  pi.on("tool_result", (event, ctx) => translateAskResult(event, piTranslationHost(pi, ctx), settings()));
}
