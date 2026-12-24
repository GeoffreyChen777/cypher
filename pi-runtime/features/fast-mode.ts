/**
 * Fast mode, one module for both runtimes (docs/design/runtimes.md §7.1): the
 * state formats, the start rules and the `/fast` toggle. The Pi extension
 * (`extensions/cypher-fast-mode.ts`) applies it as GPT Fast mode: `/fast` adds
 * OpenAI's `service_tier: "priority"` to requests for GPT models from 5.4 on.
 * The Claude driver (`claude-driver/fast-mode.ts`) applies it as Claude Code's
 * own fast mode (`settings.fastMode`, `Query.applyFlagSettings`).
 *
 * A model is an OpenAI model when its provider or id says "openai" or "gpt",
 * and it qualifies when the version after "gpt" is at least
 * MINIMUM_GPT_VERSION, so new releases (gpt-6.1-sol, gpt-7, …) qualify
 * without a change here. Ids without a GPT version (o3, gpt-oss-120b, an
 * Azure deployment name) are left alone: there is nothing to compare.
 *
 * Replaces the gpt-fast-pi package and keeps its state formats, so chats
 * toggled under it keep their setting and the engine's `/` menu
 * (crates/engine/src/pi/session_modes.rs) reads both alike:
 * - each toggle appends a `gpt-fast-pi.state` custom entry; the last one on
 *   the session's branch wins;
 * - without one, `"pi-gpt-fast-mode": {"enabled": true}` in the agent's
 *   settings.json turns it on.
 *
 * A run Cypher starts for a workspace (a plan's session, a routine) may ask
 * for it in `CYPHER_FAST_MODE` (`on`/`off`). A request is applied once, as a
 * toggle of its own, and remembered in a `cypher-fast-mode.requested` entry:
 * later runs asking the same leave the owner's own `/fast` alone, and a run
 * asking something new (the routine was changed) applies that.
 */

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { sessionEnv } from "../session-context.ts";

export const FAST_SERVICE_TIER = "priority";
export const MINIMUM_GPT_VERSION = [5, 4];
export const STATE_ENTRY_TYPE = "gpt-fast-pi.state";
export const REQUESTED_ENTRY_TYPE = "cypher-fast-mode.requested";
export const REQUEST_ENV = "CYPHER_FAST_MODE";
export const STATE_VERSION = 1;
const DEFAULT_FIELD = "pi-gpt-fast-mode";

export type ModelRef = { provider?: string; id?: string };
export type SessionEntry = { type?: string; customType?: string; data?: unknown };

export function isOpenAiModel(model: ModelRef): boolean {
  return /openai|gpt/i.test(`${model.provider ?? ""}/${model.id ?? ""}`);
}

/** The version a model id names after "gpt": `gpt-6.1-sol` is [6, 1]. */
export function gptVersion(id: string): number[] | undefined {
  const match = /gpt-?(\d+(?:\.\d+)*)/i.exec(id);
  return match?.[1].split(".").map(Number);
}

/** Part by part, a missing part counting as 0: [6] > [5, 4] > [5]. */
export function versionAtLeast(version: number[], minimum: number[]): boolean {
  for (let index = 0; index < Math.max(version.length, minimum.length); index++) {
    const part = version[index] ?? 0;
    const floor = minimum[index] ?? 0;
    if (part !== floor) return part > floor;
  }
  return true;
}

export function supportsFastMode(model: ModelRef | undefined): boolean {
  if (!model?.id || !isOpenAiModel(model)) return false;
  const version = gptVersion(model.id);
  return !!version && versionAtLeast(version, MINIMUM_GPT_VERSION);
}

/**
 * Decide from the serialized request, which names the model that will
 * actually run. That differs from the selected model when a routing provider
 * resolves the selection per turn; the selection's provider only counts when
 * the request runs the selected model.
 */
export function shouldApplyFastMode(selected: ModelRef | undefined, payload: unknown): boolean {
  if (!payload || typeof payload !== "object") return false;
  const id = (payload as Record<string, unknown>).model;
  if (typeof id !== "string") return false;
  return supportsFastMode({ provider: id === selected?.id ? selected?.provider : undefined, id });
}

/** The agent's default (`settings.json`), read again at every session start. */
export function defaultEnabled(agentDir: string | undefined = sessionEnv().PI_CODING_AGENT_DIR): boolean {
  if (!agentDir) return false;
  try {
    const settings = JSON.parse(readFileSync(join(agentDir, "settings.json"), "utf8"));
    return settings?.[DEFAULT_FIELD]?.enabled === true;
  } catch {
    return false;
  }
}

/** The last toggle on the session's branch, if any. */
export function sessionState(entries: SessionEntry[]): boolean | undefined {
  for (let index = entries.length - 1; index >= 0; index--) {
    const entry = entries[index];
    if (entry?.type !== "custom" || entry.customType !== STATE_ENTRY_TYPE) continue;
    const data = entry.data as { version?: unknown; enabled?: unknown } | undefined;
    if ((data?.version === undefined || data.version === STATE_VERSION) && typeof data?.enabled === "boolean") {
      return data.enabled;
    }
  }
  return undefined;
}

/** What the run's environment asks for, if anything. */
export function requestedState(env: Record<string, string | undefined> = sessionEnv()): boolean | undefined {
  const value = env[REQUEST_ENV]?.trim().toLowerCase();
  if (value === "on") return true;
  if (value === "off") return false;
  return undefined;
}

/** The last request applied on the session's branch, if any. */
export function lastRequested(entries: SessionEntry[]): boolean | undefined {
  for (let index = entries.length - 1; index >= 0; index--) {
    const entry = entries[index];
    if (entry?.type !== "custom" || entry.customType !== REQUESTED_ENTRY_TYPE) continue;
    const enabled = (entry.data as { enabled?: unknown } | undefined)?.enabled;
    if (typeof enabled === "boolean") return enabled;
  }
  return undefined;
}

/**
 * The switch at a session's start, and the entries to append: a request
 * not applied yet becomes the state; otherwise the session's last toggle,
 * else the default.
 */
export function startState(
  entries: SessionEntry[],
  requested: boolean | undefined,
  fallback: () => boolean,
): { enabled: boolean; append: Array<[string, unknown]> } {
  const state = sessionState(entries);
  if (requested === undefined || requested === lastRequested(entries)) {
    return { enabled: state ?? fallback(), append: [] };
  }
  const append: Array<[string, unknown]> = [[REQUESTED_ENTRY_TYPE, { enabled: requested }]];
  if (state !== requested) append.push([STATE_ENTRY_TYPE, { version: STATE_VERSION, enabled: requested }]);
  return { enabled: requested, append };
}

/**
 * What `/fast <args>` asks for (docs/design/commands.md §2.2, one command on both runtimes):
 * `on` or `off` sets the switch, nothing toggles it; `null` for anything else (the usage text).
 */
export function fastArgument(args: unknown): boolean | undefined | null {
  const word = String(Array.isArray(args) ? args.join(" ") : (args ?? "")).trim().toLowerCase();
  if (word === "") return undefined;
  if (word === "on") return true;
  if (word === "off") return false;
  return null;
}

export const FAST_USAGE = "Use /fast to switch Fast mode, or /fast on, /fast off.";

/** What the switch needs from its runtime: the session's entries and a way to add one. */
export interface FastModeHost {
  /** The session's branch (Pi: `sessionManager.getBranch()`; Claude: the chat's sidecar). */
  entries(): SessionEntry[];
  appendEntry(type: string, data: unknown): void;
}

/**
 * The chat's switch. `start` applies the session's state at a session start
 * (a request not applied yet, else the last toggle, else the default);
 * `toggle` is `/fast`, recorded as a toggle of its own.
 */
export class FastModeSwitch {
  enabled: boolean;
  private readonly fallback: () => boolean;

  constructor(fallback: () => boolean = () => defaultEnabled()) {
    this.fallback = fallback;
    this.enabled = fallback();
  }

  start(host: FastModeHost, requested: boolean | undefined = requestedState()): boolean {
    const start = startState(host.entries(), requested, this.fallback);
    for (const [type, data] of start.append) host.appendEntry(type, data);
    this.enabled = start.enabled;
    return this.enabled;
  }

  toggle(host: FastModeHost): boolean {
    this.enabled = !this.enabled;
    host.appendEntry(STATE_ENTRY_TYPE, { version: STATE_VERSION, enabled: this.enabled });
    return this.enabled;
  }

  /** `/fast [on|off]`: `wanted` set (recorded only when it changes), else a toggle. */
  command(host: FastModeHost, wanted: boolean | undefined): boolean {
    if (wanted === undefined || wanted !== this.enabled) return this.toggle(host);
    return this.enabled;
  }
}
