/**
 * What the permission library needs from the runtime that hosts a chat
 * (docs/design/runtimes.md §5.1). The library depends on these interfaces
 * only, never on a runtime's own types: the Pi extension
 * (`extensions/cypher-permissions.ts`) is one adapter, building them from
 * Pi's `ExtensionContext`; the Claude driver is the other (phase 2).
 *
 * Two lifetimes:
 * - `ChatHost`: once per chat process (`Permissions.useHost`), for what
 *   outlives a tool call: the chat's own session entries and transcript, and
 *   the engine's current view of the owner's words and the chat's level.
 * - `RequestHost`: once per decision (every `Permissions` entry point takes
 *   one), for what belongs to the call being decided: its folder, the dialog,
 *   the conversation so far, the reviewing model and a way to stop the turn.
 *
 * Everything file-backed (permissions.json, the level file, the ledger,
 * denials, the audit log, task ids) is the library's own and stays where it
 * is; a host provides none of it.
 */
import type { OwnerWords } from "./explicit.ts";

/** One entry of the chat's transcript, in Pi's session-entry shape (custom entries carry `customType` and `data`). */
export type HostEntry = { type?: string; customType?: string; data?: unknown; message?: { role?: string; content?: unknown } };

/** The owner-facing dialog: a question with options (Pi: `ctx.ui.select`), and a passing notice. */
export interface UiLike {
  select(title: string, options: string[], opts?: { signal?: AbortSignal; timeout?: number }): Promise<string | undefined>;
  notify(message: string, type?: "info" | "warning" | "error"): void;
}

/** What one decision needs from its host: the UI, the session, the judge's model and a way to stop the turn. */
export interface RequestHost {
  cwd: string;
  hasUI: boolean;
  ui: UiLike;
  signal?: AbortSignal;
  /** The conversation so far (the judge's context, the owner's turns). */
  branch(): readonly HostEntry[];
  /** One completion from the judge model; undefined when it gives none, or it throws with why. */
  complete?(system: string, prompt: string, signal: AbortSignal): Promise<string | undefined>;
  abort?(): void;
  /** The tool call a dialog gates, so Cypher files the dialog under it. */
  toolCallId?: string;
  /** Who asks, for the permission card's "Requested by" (what the host knows: runtime, model, session name). */
  requester?: { runtime?: string; model?: string; session?: string };
}

/** What the chat's host provides for as long as the chat's process runs. */
export interface ChatHost {
  /** Persist one custom session entry (chat grants, roots, created records). */
  appendEntry(type: string, data: unknown): void;
  /** The chat's own transcript (what its tools wrote before this process). */
  transcript(): readonly HostEntry[];
  /** The owner's words as the engine knows them now; undefined: none newer could be had. */
  ownerWordsNow?(): Promise<OwnerWords | undefined>;
  /** The level the engine holds this run to now (a sandbox wire name); undefined: the engine couldn't be asked. */
  levelNow?(): Promise<string | undefined>;
}

const SESSION_CONTEXT_SYMBOL = Symbol.for("cypher.pi.sessionContext.v1");

/** Active session env inside a multiplexed worker, or `process.env` when run standalone. */
export function hostEnv(): NodeJS.ProcessEnv {
  const storage = (globalThis as Record<symbol, { getStore?: () => { env?: NodeJS.ProcessEnv } | undefined } | undefined>)[
    SESSION_CONTEXT_SYMBOL
  ];
  return storage?.getStore?.()?.env ?? process.env;
}
