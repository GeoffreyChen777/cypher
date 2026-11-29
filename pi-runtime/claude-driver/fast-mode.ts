/**
 * Fast mode on a Claude chat: the Claude driver's adapter of the shared module
 * (features/fast-mode.ts, docs/design/runtimes.md §7.1). The switch, its state entries
 * (`gpt-fast-pi.state`, `cypher-fast-mode.requested`) and its start rules are the module's, kept
 * in the chat's sidecar; what it switches is Claude Code's own fast mode:
 *
 * - at start: `settings: {fastMode}` (the flag-tier overlay) with the switch's state;
 * - `/fast` and a `level {fastMode}` frame: `Query.applyFlagSettings({fastMode})`;
 * - what Claude Code reports back: `fast_mode_state` (`off`/`cooldown`/`on`) and
 *   `fast_mode_disabled_reason` on init and every result (probe e). While the switch is on and
 *   Claude Code says it is not, the owner gets one notice per reason (on the owner's account:
 *   `extra_usage_disabled`, so fast mode never engages there).
 *
 * The start config's `fastMode` is the run's request (`modelOptions.fast`), as `CYPHER_FAST_MODE`
 * is on Pi: `true`/`false` applied once, `null`/absent no request.
 */
import { defaultEnabled, FAST_USAGE, FastModeSwitch, fastArgument } from "../features/fast-mode.ts";
import type { FastModeHost } from "../features/fast-mode.ts";

/** Why Claude Code does not serve fast mode (`fast_mode_disabled_reason`, sdk.d.ts), in words. */
const REASONS: Record<string, string> = {
  free: "it needs a paid Claude plan",
  preference: "it is turned off in Claude Code's own settings",
  extra_usage_disabled: "it needs extra usage enabled on the Claude account",
  network_error: "Claude Code could not check it (network error)",
  not_first_party: "it is only offered on Anthropic's own API",
  disabled_by_env: "it is disabled by the environment",
  model_not_allowed: "this model does not offer it",
  sdk_opt_in_required: "it was not requested for this session",
  pending: "Claude Code is still checking whether it is available",
};

export function reasonText(reason: string): string {
  return REASONS[reason] ?? `Claude Code reports ${reason}`;
}

export interface FastModeChat extends FastModeHost {
  /** `Query.applyFlagSettings`, when the query is running. */
  apply(settings: { fastMode: boolean }): Promise<void>;
  /** Whether the chat's model supports fast mode (`supportedModels()[].supportsFastMode`); undefined: unknown. */
  supports(): Promise<boolean | undefined>;
  /** The chat's model, for the message. */
  model(): string | undefined;
  agentDir?: string;
}

export class ChatFastMode {
  readonly fast: FastModeSwitch;
  private readonly chat: FastModeChat;
  /** The reason last told to the owner (reset when the state changes). */
  private told: string | undefined;

  constructor(chat: FastModeChat) {
    this.chat = chat;
    this.fast = new FastModeSwitch(() => defaultEnabled(chat.agentDir ?? process.env.PI_CODING_AGENT_DIR));
  }

  get enabled(): boolean {
    return this.fast.enabled;
  }

  /** The switch at the driver's start (the value of `settings.fastMode`). */
  start(requested: boolean | null | undefined): boolean {
    return this.fast.start(this.chat, typeof requested === "boolean" ? requested : undefined);
  }

  /** `/fast`: toggled, recorded, applied; the text the owner reads and its level. */
  async toggle(): Promise<{ text: string; level: "info" | "warning" }> {
    const enabled = this.fast.toggle(this.chat);
    return this.applied(enabled);
  }

  /** `/fast [on|off]` typed as a prompt (docs/design/commands.md §2.2): set, or toggled when bare. */
  async command(args: string): Promise<{ text: string; level: "info" | "warning" }> {
    const wanted = fastArgument(args);
    if (wanted === null) return { text: FAST_USAGE, level: "warning" };
    if (wanted === undefined) return this.toggle();
    return (await this.set(wanted)) ?? { text: wanted ? "Fast mode is already on." : "Fast mode is already off.", level: "info" };
  }

  /** The engine's `level {fastMode}`: the chat's toggle set to a value (recorded only when it changes). */
  async set(enabled: boolean): Promise<{ text: string; level: "info" | "warning" } | undefined> {
    if (enabled === this.fast.enabled) {
      await this.chat.apply({ fastMode: enabled });
      return undefined;
    }
    this.fast.toggle(this.chat);
    return this.applied(enabled);
  }

  private async applied(enabled: boolean): Promise<{ text: string; level: "info" | "warning" }> {
    this.told = undefined;
    await this.chat.apply({ fastMode: enabled });
    if (!enabled) return { text: "Fast mode disabled.", level: "info" };
    const supported = await this.chat.supports().catch(() => undefined);
    if (supported === false) return { text: `Fast mode enabled, but ${this.chat.model() ?? "the current model"} does not support it.`, level: "warning" };
    return { text: "Fast mode enabled.", level: "info" };
  }

  /** An SDK init or result: a notice when the switch is on and Claude Code is not using it. */
  observe(message: any): string | undefined {
    const state = message?.fast_mode_state;
    if (typeof state !== "string") return undefined;
    if (!this.fast.enabled || state === "on") {
      this.told = undefined;
      return undefined;
    }
    const reason = typeof message.fast_mode_disabled_reason === "string" ? message.fast_mode_disabled_reason : state;
    if (this.told === reason) return undefined;
    this.told = reason;
    if (state === "cooldown") return "Fast mode is cooling down; Claude Code uses standard speed for now.";
    return `Fast mode is on for this chat, but Claude Code is not using it: ${reasonText(reason)} (${reason}).`;
  }
}
