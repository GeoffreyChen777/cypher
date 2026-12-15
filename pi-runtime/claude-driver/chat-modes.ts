/**
 * The Claude driver's adapter of Cypher's prompt blocks and per-chat modes (docs/design/commands.md
 * §1.2, step 5), as Pi's extensions are Pi's:
 *
 * - the chat-rendering block and `/explain` come from the app-shipped files the engine loads into
 *   every Pi (crates/harness/src/pi/chat-rendering.ts, explain.ts), named in the start config
 *   (`chatRenderingModule`, `explainModule`), so the texts and the command's rules are Pi's;
 * - the project's context files come from Pi's own loader (`loadProjectContextFiles`, patched to
 *   the cwd only) and go into the prompt as Pi's `<project_context>` section;
 * - `/explain` keeps Pi's `cypher-explain.state` entries in the chat's sidecar (the engine's `/`
 *   menu reads them there, session_modes.rs `read_claude`); `/explain` (on) asks for the page now:
 *   the prompt Claude Code gets is the command's first prompt, as Pi's `sendUserMessage`;
 * - `/scripts` keeps Pi's `cypher-codemode.state` entries; Cypher's `codemode` tool
 *   (tools/codemode.ts) refuses a call while they say off.
 *
 * Claude Code's prompt is fixed for a session (and, where it records one, for its resumes), so a
 * change after the start reaches the model as a note ahead of the next message (`note`), as
 * `/orchestrate` does (claude-driver/subagents.ts): what the model was told last is recorded in
 * the sidecar (`EXPLAIN_GIVEN_ENTRY`, `SCRIPTS_GIVEN_ENTRY`), so a later driver knows it too.
 */
import { pathToFileURL } from "node:url";

import { CODEMODE_TOOL, SCRIPTS_STATE_ENTRY, scriptsState, scriptsStateData } from "../tools/codemode.ts";
import type { ContextFile } from "../features/prompt-blocks.ts";
import type { ClaudeChatHost } from "./claude-host.ts";

/** Minimal driver surface needed by `chatModes` (shared by both Claude and Antigravity drivers). */
export interface ModesDriver {
  config?: { cwd: string } | undefined;
  chatHost?: ClaudeChatHost | undefined;
}

/** Config fields `chatModes.load` reads from a driver's StartConfig. */
export interface ModesConfig {
  chatRenderingModule?: string | null;
  explainModule?: string | null;
}

/** The sidecar entry naming what the model was told last about the explainer (`{enabled, focus?}`). */
export const EXPLAIN_GIVEN_ENTRY = "cypher-explain.given";
/** The sidecar entry naming whether the model was told last that scripts are on (`{enabled}`). */
export const SCRIPTS_GIVEN_ENTRY = "cypher-codemode.given";

type ExplainState = { enabled: boolean; focus?: string };

/** What the driver reads from the app's explain.ts (all of it exported there). */
export interface ExplainModule {
  STATE_ENTRY_TYPE: string;
  EXPLAIN_TITLE: string;
  sessionState(entries: unknown[]): ExplainState;
  parseArgs(args: string): { action: "on"; focus?: string } | { action: "off" } | { action: "status" };
  firstPrompt(focus?: string): string;
  trackingBlock(focus?: string): string;
  statusText(state: ExplainState): string;
  STOPPED_TEXT: string;
}

export type ModeReply = { text: string; level: "info" | "warning" | "error" } | { prompt: string };

export interface ChatModesOptions {
  /** The project's context files for a cwd (Pi's `loadProjectContextFiles`); none without it. */
  contextFiles?(cwd: string): ContextFile[];
  /** Tests: the modules, instead of importing the config's paths. */
  modules?: { chatRendering?: string; explain?: ExplainModule };
  /** MCP tool name prefix used in `/scripts` system reminders (default: `"mcp__cypher__"`). */
  toolPrefix?: string;
}

export interface ChatModes {
  /** Import the app's files the start config names. */
  load(config: ModesConfig): Promise<void>;
  /** The prompt's parts at start: the chat-rendering block, the explainer's block when on, the context files. */
  promptParts(driver: ModesDriver): { chatRendering?: string; explain?: string; contextFiles: ContextFile[] };
  /** Whether scripts are on for the chat now (the `codemode` tool's switch). */
  scriptsEnabled(driver: ModesDriver): boolean;
  /** The driver registered the `codemode` tool (a child's profile may leave it out). */
  scriptsOffered(offered: boolean): void;
  /** A change since the model was last told, once. */
  note(driver: ModesDriver): string | undefined;
  /** `/explain`, `/scripts`; undefined: not one of them. */
  command(name: string, args: string, driver: ModesDriver): ModeReply | undefined;
}

const sameExplain = (a: ExplainState, b: ExplainState) => a.enabled === b.enabled && (!a.enabled || (a.focus ?? "") === (b.focus ?? ""));

type Entry = { type?: unknown; customType?: unknown; data?: unknown };

/** The last `given` entry of this type, if any. */
function lastGiven<T>(entries: readonly unknown[], type: string): T | undefined {
  let given: T | undefined;
  for (const entry of entries as Entry[]) if (entry?.type === "custom" && entry.customType === type && entry.data && typeof entry.data === "object") given = entry.data as T;
  return given;
}

/** The note a change of the explainer is told the model with. */
export function explainNote(module: ExplainModule, state: ExplainState): string {
  const body = state.enabled
    ? `The owner turned on the live session explainer for this chat (/explain). Follow the instructions below from now on.\n\n${module.trackingBlock(state.focus)}`
    : `The owner turned the live session explainer off for this chat (/explain off): stop updating the "${module.EXPLAIN_TITLE}" artifact; the <cypher_explain> instructions in your system prompt no longer apply.`;
  return ["<system-reminder>", body, "</system-reminder>"].join("\n");
}

/** The note a change of the scripts switch is told the model with. */
export function scriptsNote(enabled: boolean, toolPrefix = "mcp__cypher__"): string {
  const body = enabled
    ? `The owner turned scripts back on for this chat (/scripts on): ${toolPrefix}${CODEMODE_TOOL} runs again.`
    : `The owner turned scripts off for this chat (/scripts off): don't call ${toolPrefix}${CODEMODE_TOOL}; call the tools directly.`;
  return ["<system-reminder>", body, "</system-reminder>"].join("\n");
}

export function chatModes(options: ChatModesOptions = {}): ChatModes {
  let chatRendering = options.modules?.chatRendering;
  let explain = options.modules?.explain;
  const toolPrefix = options.toolPrefix ?? "mcp__cypher__";
  /** The explainer's state the prompt was started with. */
  let started: ExplainState = { enabled: false };
  let offered = false;
  const entries = (driver: ModesDriver) => (driver.chatHost?.transcript() ?? []) as unknown[];
  const explainState = (driver: ModesDriver): ExplainState => (explain ? explain.sessionState(entries(driver)) : { enabled: false });

  const load = async (path: string | null | undefined) => (path ? await import(pathToFileURL(path).href) : undefined);

  return {
    async load(config) {
      if (!options.modules) {
        const [rendering, explainer] = await Promise.all([load(config.chatRenderingModule), load(config.explainModule)]);
        if (typeof rendering?.CHAT_RENDERING === "string") chatRendering = rendering.CHAT_RENDERING;
        const needed = ["sessionState", "parseArgs", "firstPrompt", "trackingBlock", "statusText"];
        if (explainer && needed.every((name) => typeof explainer[name] === "function")) explain = explainer as ExplainModule;
      }
    },

    promptParts(driver) {
      started = explainState(driver);
      let contextFiles: ContextFile[] = [];
      try {
        contextFiles = options.contextFiles?.(driver.config!.cwd) ?? [];
      } catch (error) {
        process.stderr.write(`claude-driver: the project's context files could not be read: ${String(error)}\n`);
      }
      return {
        chatRendering,
        explain: started.enabled && explain ? explain.trackingBlock(started.focus) : undefined,
        contextFiles,
      };
    },

    scriptsEnabled: (driver) => scriptsState(entries(driver)) ?? true,

    scriptsOffered(value) {
      offered = value;
    },

    note(driver) {
      if (!driver.chatHost) return undefined;
      const all = entries(driver);
      const notes: string[] = [];
      if (explain) {
        const now = explainState(driver);
        const given = lastGiven<ExplainState>(all, EXPLAIN_GIVEN_ENTRY);
        const told = given ?? started;
        if (!sameExplain(now, told)) notes.push(explainNote(explain, now));
        if (!given || !sameExplain(now, told)) driver.chatHost.appendEntry(EXPLAIN_GIVEN_ENTRY, now.enabled ? now : { enabled: false });
      }
      if (offered) {
        // A session's tools are its start's: the model sees `codemode` as usable until told otherwise.
        const now = scriptsState(all) ?? true;
        const given = lastGiven<{ enabled?: unknown }>(all, SCRIPTS_GIVEN_ENTRY);
        const told = typeof given?.enabled === "boolean" ? given.enabled : true;
        if (now !== told) notes.push(scriptsNote(now, toolPrefix));
        if (!given || now !== told) driver.chatHost.appendEntry(SCRIPTS_GIVEN_ENTRY, { enabled: now });
      }
      return notes.length ? notes.join("\n\n") : undefined;
    },

    command(name, args, driver) {
      if (name === "explain") {
        if (!explain) return { text: "The session explainer needs a newer Cypher on this device.", level: "warning" };
        const state = explainState(driver);
        const request = explain.parseArgs(args);
        if (request.action === "status") return { text: explain.statusText(state), level: "info" };
        if (request.action === "off") {
          driver.chatHost!.appendEntry(explain.STATE_ENTRY_TYPE, { version: 1, ...state, enabled: false });
          return { text: explain.STOPPED_TEXT, level: "info" };
        }
        const focus = request.focus ?? state.focus;
        driver.chatHost!.appendEntry(explain.STATE_ENTRY_TYPE, { version: 1, enabled: true, ...(focus ? { focus } : {}) });
        return { prompt: explain.firstPrompt(focus) };
      }
      if (name === "scripts") {
        const requested = args.trim().toLowerCase();
        const current = scriptsState(entries(driver)) ?? true;
        const next = requested === "on" ? true : requested === "off" ? false : !current;
        // As on Pi: a chat whose tools leave codemode out (a child's profile) has no scripts.
        if (next && !offered) return { text: "Scripts are not available in this chat.", level: "warning" };
        driver.chatHost!.appendEntry(SCRIPTS_STATE_ENTRY, scriptsStateData(next));
        return { text: next ? "Scripts on." : "Scripts off.", level: "info" };
      }
      return undefined;
    },
  };
}
