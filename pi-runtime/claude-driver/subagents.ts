/**
 * Subagents on a Claude chat: the Claude driver's adapter of the shared Cypher `subagent` feature
 * (docs/design/runtimes.md §6.4, D5, §15.15, §15.16), as `extensions/cypher-subagents.ts` is Pi's.
 * The tool, its profiles and model options, the background outbox, the inspector's board, the
 * messaging channel, the delegation section and the commands' text and logic are the shared
 * module's (`../tools/subagent.ts` and its siblings); this file only wires them to the driver:
 *
 * - the tools go to the driver's tool server (`tools`): a parent gets `subagent` and its
 *   `send_message` / `reply_message`, a child chat (`PI_SUBAGENT_ROLE=child`) only the child's
 *   messaging tools (`send_message`, `read_inbox`, `reply_message`), exactly what Pi registers in
 *   each; a child never delegates further;
 * - the messaging channel's router starts with the tools and stops when the driver closes; a
 *   running child's message to the parent goes into CC's input as the driver delivers a background
 *   result (`Driver.deliver`: folded into a running turn, a turn of its own when parked), so the
 *   model answers it with `reply_message`, as Pi's `sendMessage(…, {triggerTurn: true})`;
 * - the board goes out as the `subagentStatus` event, the outbox lives in the chat's sidecar;
 * - `/orchestrate`, `/subagents`, `/subagent-status`, `/subagent-retry` are answered through the
 *   feature's `command` (the driver answers them as it answers `/fast`; the Claude host lists
 *   them, `ClaudeHarness::commands`);
 * - the delegation section ends the prompt at start (`promptSection`). Pi rebuilds its prompt for
 *   every turn, so `/orchestrate on|off` takes effect from the next prompt; Claude Code's prompt
 *   is fixed for a session (and, where Claude Code records it, for every later resume of it), so
 *   a change after the start reaches the model as a note ahead of the next message the driver
 *   gives Claude Code (`note`): the section now in force, which replaces the one in its prompt.
 *   Which section the model was given last is recorded in the sidecar
 *   (`DELEGATION_GIVEN_ENTRY`), so a later driver of the chat knows it too.
 */
import type { CypherTool } from "../tools/tool.ts";
import type { EngineClient } from "../tools/subagent-host.ts";
import { childMessagingTools } from "../tools/subagent-messages.ts";
import { subagentStatusEvent } from "../tools/subagent-status.ts";
import { delegationSection, isChildRun, ORCHESTRATOR_PROMPT_MARKER, orchestratorMode, orchestratorPrompt, SUBAGENT_USAGE_DISABLED_GUARD, subagents } from "../tools/subagent.ts";
import type { CommandReply, Subagents } from "../tools/subagent.ts";
import type { Driver, StartConfig } from "./driver.ts";

/** The sidecar entry naming the delegation section the model was given last (`{orchestrate}`): the prompt's at its session's first message, or a note's since. */
export const DELEGATION_GIVEN_ENTRY = "cypher-delegation.given";

export interface ClaudeSubagentsOptions {
  /** Where profiles live, in order (the Runtime's `agents/`, then `<agentDir>/agents`). */
  agentDirs(): string[];
  /** stdout's frames (the board's `subagentStatus` event). */
  write(frame: object): void;
  /** The run's env (`PI_SUBAGENT_ROLE`, `CYPHER_CHAT_ID`, the engine's socket); else the process's. */
  env?: NodeJS.ProcessEnv;
  /** Tests: the engine's client, a fixed channel root, run ids. */
  connect?: () => Promise<EngineClient>;
  messageRoot?: string;
  mint?: () => string;
}

/** What the driver is given (`DriverDeps`' subagent hooks), one per chat. */
export interface ClaudeSubagents {
  /** Whether this chat is a subagent's own (it delegates no further). */
  readonly child: boolean;
  /** The chat's subagent tools; a parent's channel starts here. */
  tools(config: StartConfig, driver: Driver): CypherTool<any, any>[];
  /** The outbox, once the first prompt has gone to Claude Code. */
  started(driver: Driver): void;
  /** The delegation section the prompt ends with (none in a child). */
  promptSection(driver: Driver): string | undefined;
  /** What the model must read ahead of the next message: a delegation change since it was last told. */
  note(driver: Driver): string | undefined;
  /** `/orchestrate`, `/subagents`, `/subagent-status`, `/subagent-retry`; `undefined`: not one of them. */
  command(name: string, args: string, driver: Driver): CommandReply | undefined;
  /** The driver closes: the channel ends (recorded background runs stay owed). */
  closed(driver: Driver): void;
  /** The shared feature (tests); undefined in a child or before `tools`. */
  readonly feature: Subagents | undefined;
}

type Entry = { type?: unknown; customType?: unknown; data?: unknown };

/** The orchestration mode the model was given last, by the sidecar; `undefined`: never recorded. */
function givenMode(entries: readonly unknown[]): boolean | undefined {
  let given: boolean | undefined;
  for (const entry of entries as Entry[]) {
    const data = entry?.data as { orchestrate?: unknown } | undefined;
    if (entry?.type === "custom" && entry.customType === DELEGATION_GIVEN_ENTRY && typeof data?.orchestrate === "boolean") given = data.orchestrate;
  }
  return given;
}

/** The note a change of delegation is told the model with: the section now in force, in place of its prompt's. */
export function delegationNote(orchestrate: boolean): string {
  const [what, replaced, section] = orchestrate
    ? ["on (/orchestrate on)", "the Subagent Usage Policy", orchestratorPrompt()]
    : ["off (/orchestrate off)", "the orchestrator instructions", SUBAGENT_USAGE_DISABLED_GUARD];
  return [
    "<system-reminder>",
    `The owner turned adaptive orchestration ${what} for this chat. The section below replaces ${replaced} in your system prompt from now on.`,
    "",
    section,
    "</system-reminder>",
  ].join("\n");
}

export function claudeSubagents(options: ClaudeSubagentsOptions): ClaudeSubagents {
  const env = options.env ?? process.env;
  const child = isChildRun(env);
  let feature: Subagents | undefined;
  /** The mode the prompt was started with; `undefined`: no section to keep current (a child, or a profile prompt that carries the orchestrator's). */
  let started: boolean | undefined;
  const entries = (driver: Driver) => driver.chatHost?.transcript() ?? [];

  return {
    child,
    get feature() {
      return feature;
    },

    tools(config, driver) {
      if (child) return childMessagingTools();
      feature = subagents({
        agentDirs: options.agentDirs,
        // This runtime's model as Pi names it (a thinking-only call keeps the parent's model, as on Pi).
        parentModel: () => {
          const model = driver.mapper?.initModel ?? config.model;
          return model ? `claude-bridge/${model}` : undefined;
        },
        cwd: () => config.cwd,
        deliver: (text) => driver.deliver(text),
        // A running child's message: into the chat as a message of its own, so the model can answer it.
        inject: (message) => {
          if (!driver.deliver(message.content)) throw new Error("The parent chat is closing.");
        },
        // The background runs' outbox: the chat's sidecar, read back on resume.
        store: { entries: () => entries(driver), append: (type, data) => driver.chatHost!.appendEntry(type, data) },
        // The inspector's board: the very event the Pi harness makes of Pi's `cypher.subagents.v1` status.
        status: (text) => options.write({ type: "event", event: subagentStatusEvent(text) }),
        env,
        ...(options.connect ? { connect: options.connect } : {}),
        ...(options.messageRoot !== undefined ? { messageRoot: options.messageRoot } : {}),
        ...(options.mint ? { mint: options.mint } : {}),
      });
      // Pi's `session_start`: the channel's root and router (one driver is one chat).
      feature.start({ id: env.CYPHER_CHAT_ID || config.resume || "chat" });
      return [feature.tool, ...feature.messagingTools()];
    },

    started: () => void feature?.recover(),

    promptSection(driver) {
      if (!feature) return undefined;
      const base = driver.config?.appendSystemPrompt ?? "";
      const section = delegationSection(entries(driver), base);
      started = base.includes(ORCHESTRATOR_PROMPT_MARKER) ? undefined : orchestratorMode(entries(driver));
      return section;
    },

    note(driver) {
      if (!feature || started === undefined || !driver.chatHost) return undefined;
      const all = entries(driver);
      const now = orchestratorMode(all);
      const given = givenMode(all);
      const told = given ?? started;
      // The first message of this chat with this record: the prompt's section is what the model has.
      if (now === told) {
        if (given === undefined) driver.chatHost.appendEntry(DELEGATION_GIVEN_ENTRY, { orchestrate: told });
        return undefined;
      }
      driver.chatHost.appendEntry(DELEGATION_GIVEN_ENTRY, { orchestrate: now });
      return delegationNote(now);
    },

    command: (name, args) => feature?.command(name, args),

    closed() {
      feature?.shutdown();
    },
  };
}
