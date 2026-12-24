/**
 * GPT Fast mode: `/fast` adds OpenAI's `service_tier: "priority"` to requests
 * for GPT models from 5.4 on. The Pi adapter of the shared module
 * (`../features/fast-mode.ts`, docs/design/runtimes.md §7.1), which holds the
 * model rules, the state formats and the start rules; this file wires Pi's
 * command and hooks to it, with Pi's behaviour unchanged.
 */

import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { defaultEnabled, FAST_SERVICE_TIER, FAST_USAGE, FastModeSwitch, fastArgument, requestedState, shouldApplyFastMode, supportsFastMode } from "../features/fast-mode.ts";
import type { FastModeHost, ModelRef, SessionEntry } from "../features/fast-mode.ts";
import { currentSessionContext, sessionEnv } from "../session-context.ts";

export * from "../features/fast-mode.ts";

function modelName(model: ModelRef | undefined): string {
  return model ? `${model.provider ?? "unknown"}/${model.id ?? "unknown"}` : "the current model";
}

export default function cypherFastMode(pi: ExtensionAPI): void {
  const sessionCtx = currentSessionContext();
  const fast = new FastModeSwitch(() => defaultEnabled(sessionCtx?.agentDir ?? sessionEnv(sessionCtx).PI_CODING_AGENT_DIR));
  const host = (ctx: ExtensionContext): FastModeHost => ({
    entries: () => ctx.sessionManager.getBranch() as SessionEntry[],
    appendEntry: (type, data) => pi.appendEntry(type, data),
  });

  pi.registerCommand("fast", {
    description: "Toggle GPT Fast mode (service_tier: priority)",
    handler: async (args, ctx: ExtensionContext) => {
      const wanted = fastArgument(args);
      if (wanted === null) {
        ctx.ui.notify(FAST_USAGE, "warning");
        return;
      }
      const enabled = fast.command(host(ctx), wanted);
      if (!enabled) {
        ctx.ui.notify("GPT Fast mode disabled.", "info");
      } else if (supportsFastMode(ctx.model)) {
        ctx.ui.notify(`GPT Fast mode enabled (service_tier: ${FAST_SERVICE_TIER}).`, "info");
      } else {
        ctx.ui.notify(`GPT Fast mode enabled, but ${modelName(ctx.model)} is not a supported GPT model.`, "warning");
      }
    },
  });

  pi.on("session_start", (_event, ctx) => {
    fast.start(host(ctx), requestedState(sessionEnv(sessionCtx)));
  });

  pi.on("before_provider_request", (event, ctx) => {
    if (!fast.enabled || !shouldApplyFastMode(ctx.model, event.payload)) return undefined;
    return { ...(event.payload as Record<string, unknown>), service_tier: FAST_SERVICE_TIER };
  });
}
