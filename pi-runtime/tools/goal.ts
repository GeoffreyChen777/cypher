/**
 * The goal tools of Cypher's `/goal` (docs/design/commands.md §3.4): `goal_complete`,
 * `goal_blocked` and `goal_wait`, defined once with pi-goal 0.55.0's names, descriptions,
 * schemas and limits verbatim (`src/tools.ts`, `src/wait.ts`; pi-goal's TypeBox schemas are
 * written out as the JSON schema they are), and registered by both adapters: the Pi extension
 * `extensions/cypher-goal.ts` (`tools/pi.ts`) and the Claude driver (`tools/sdk.ts`).
 *
 * The goal lives in the engine (the chat doc): each handler is one `GoalTool {chatId, tool,
 * args}` call on the agent socket, and the engine checks the call exactly as pi-goal did (stale or
 * missing goal_id, an empty, long or contradictory summary, a blocker under three turns, the wait
 * clamp) and answers the text the model reads. An accepted call ends the turn on Pi
 * (`terminate`); MCP has no such field, so on Claude the result tells the model to stop.
 *
 * Registered always, active goal or not, so the schemas stay cache-stable (pi-goal keeps "Goal
 * helper names, definitions, and active prompt metadata stable").
 */
import { pathToFileURL } from "node:url";

import type { CypherTool, ToolResult } from "./tool.ts";
import { currentSessionContext, sessionEnv } from "../session-context.ts";

/** pi-goal's limits (`src/tools.ts`, `src/runtime.ts`, `src/wait.ts`). */
export const MAX_GOAL_ID_LENGTH = 128;
export const MAX_COMPLETION_SUMMARY_LENGTH = 4_000;
export const MAX_BLOCKER_REASON_LENGTH = 1_000;
export const MAX_BLOCKER_EVIDENCE_LENGTH = 4_000;
export const MAX_GOAL_WAIT_REASON_LENGTH = 1_000;
export const MIN_GOAL_WAIT_DELAY_MS = 10_000;
export const MAX_GOAL_WAIT_DELAY_MS = 2_147_483_647;

export const GOAL_TOOL_NAMES = ["goal_complete", "goal_blocked", "goal_wait"] as const;

/** What the Claude driver appends to an accepted call's result (MCP cannot end the turn). */
export const STOP_NOTE = "Stop working on this goal now: end your turn without further tool calls.";

const CALL_TIMEOUT_MS = 30_000;

type EngineClient = {
  call(method: string, params?: unknown, options?: { timeoutMs?: number }): Promise<any>;
  close?(): void;
};

export interface GoalToolOptions {
  /** Pi: an accepted call ends the turn (`terminate: true`). Claude: the result says so instead. */
  terminate: boolean;
  /** The engine's client; default: the run's env (`CYPHER_ENGINE_CLIENT_MODULE`). */
  engine?: () => Promise<EngineClient>;
  /** The run's env (`CYPHER_CHAT_ID`); default: the process's. */
  env?: NodeJS.ProcessEnv;
}

const goalId = (description: string) => ({ type: "string", minLength: 1, maxLength: MAX_GOAL_ID_LENGTH, description });

/** The three descriptors' model-facing fields, pi-goal's verbatim. */
export const GOAL_TOOL_DEFINITIONS = [
  {
    name: "goal_complete",
    label: "Goal Complete",
    description:
      "Mark an active /goal complete only when the latest effective Goal contract explicitly says Goal mode is active, supplies the matching current goal_id, and every requirement is verified. Tool visibility alone does not activate Goal mode. Never call for ordinary work, partial progress, blockers, failures, or unverified work.",
    parameters: {
      type: "object",
      properties: {
        goal_id: goalId("The exact goal_id shown in the current active /goal prompt. Used only to reject stale completion calls from older turns."),
        summary: {
          type: "string",
          minLength: 1,
          maxLength: MAX_COMPLETION_SUMMARY_LENGTH,
          description: "State what was completed and what evidence verified it. Do not use this tool to report partial progress, blockers, failures, or remaining work.",
        },
      },
      required: ["goal_id", "summary"],
    },
  },
  {
    name: "goal_blocked",
    label: "Goal Blocked",
    description:
      "Stop an active /goal only when the latest effective Goal contract explicitly says Goal mode is active, supplies the matching current goal_id, and the same evidenced external blocker recurred for at least three consecutive Goal turns. Tool visibility alone does not activate Goal mode. Never call for ordinary clarification, uncertainty, incomplete work, or recoverable failures.",
    parameters: {
      type: "object",
      properties: {
        goal_id: goalId("The exact goal_id shown in the current active /goal prompt."),
        reason: { type: "string", minLength: 1, maxLength: MAX_BLOCKER_REASON_LENGTH, description: "The specific user or external action required to unblock the goal." },
        evidence: { type: "string", minLength: 1, maxLength: MAX_BLOCKER_EVIDENCE_LENGTH, description: "Concrete evidence from the repeated attempts that proves the impasse." },
        repeated_turns: { type: "integer", minimum: 3, description: "Number of separate turns spent trying to resolve this same blocker." },
      },
      required: ["goal_id", "reason", "evidence", "repeated_turns"],
    },
  },
  {
    name: "goal_wait",
    label: "Goal Wait",
    description: `Keep an active /goal quiet only when the latest effective Goal contract explicitly says Goal mode is active, supplies the matching current goal_id, and progress depends on an arranged external wake event or one safety deadline. Tool visibility alone does not activate Goal mode. Call goal_wait alone. Requests below ${MIN_GOAL_WAIT_DELAY_MS}ms are clamped to ${MIN_GOAL_WAIT_DELAY_MS}ms. Never call for ordinary unfinished work.`,
    parameters: {
      type: "object",
      properties: {
        goal_id: goalId("The exact goal_id shown in the current active /goal prompt."),
        reason: { type: "string", minLength: 1, maxLength: MAX_GOAL_WAIT_REASON_LENGTH, description: "Why the goal is waiting and which external event should wake it." },
        resume_after_ms: {
          type: "integer",
          minimum: 1,
          maximum: MAX_GOAL_WAIT_DELAY_MS,
          description: `Optional safety deadline in milliseconds that requests one continuation if no wake message arrives. Values below ${MIN_GOAL_WAIT_DELAY_MS} are accepted but clamped to ${MIN_GOAL_WAIT_DELAY_MS}.`,
        },
      },
      required: ["goal_id", "reason"],
    },
  },
] as const;

const resetters = new Set<() => void>();
const text = (value: string): ToolResult => ({ content: [{ type: "text", text: value }] });

/** The goal tools for one runtime's adapter. */
export function goalTools(options: GoalToolOptions): CypherTool<Record<string, unknown>, unknown>[] {
  const sessionCtx = currentSessionContext();
  const env = options.env ?? sessionEnv(sessionCtx);
  let connecting: Promise<EngineClient> | undefined;
  const reset = () => {
    const pending = connecting;
    connecting = undefined;
    void pending?.then((client) => client.close?.(), () => {});
  };
  resetters.add(reset);
  sessionCtx?.onClose(() => {
    resetters.delete(reset);
    reset();
  });
  const engine =
    options.engine ??
    (() => {
      connecting ??= (async () => {
        const module = env.CYPHER_ENGINE_CLIENT_MODULE;
        if (!module) throw new Error("the Cypher engine is not reachable from this run");
        const { connectEngine } = await import(pathToFileURL(module).href);
        return (await connectEngine(env.CYPHER_ENGINE_SOCKET ? { socketPath: env.CYPHER_ENGINE_SOCKET } : {})) as EngineClient;
      })().catch((error) => {
        connecting = undefined;
        throw error;
      });
      return connecting;
    });
  return GOAL_TOOL_DEFINITIONS.map((definition) => ({
    name: definition.name,
    label: definition.label,
    description: definition.description,
    parameters: definition.parameters,
    async handler(args, call) {
      const chatId = env.CYPHER_CHAT_ID;
      if (!chatId) return { ...text(`${definition.name} rejected: this run has no Cypher chat.`), isError: true };
      let reply: { text?: unknown; accepted?: unknown };
      try {
        const client = await engine();
        reply = await client.call("GoalTool", { chatId, tool: definition.name, args: args ?? {}, toolUseId: call.toolUseId }, { timeoutMs: CALL_TIMEOUT_MS });
      } catch (error) {
        // A dropped socket is redialed on the next call.
        if (error instanceof Error && error.message.startsWith("Engine IPC")) connecting = undefined;
        return { ...text(`${definition.name} failed: ${error instanceof Error ? error.message : String(error)}`), isError: true };
      }
      const said = typeof reply?.text === "string" ? reply.text : JSON.stringify(reply);
      const accepted = reply?.accepted === true;
      const result: ToolResult & { terminate?: boolean } = text(accepted && !options.terminate ? `${said}\n\n${STOP_NOTE}` : said);
      result.details = { tool: definition.name, accepted, ...(typeof args?.goal_id === "string" ? { goal_id: args.goal_id } : {}) };
      if (accepted && options.terminate) result.terminate = true;
      return result;
    },
  }));
}

/** Tests: forget the cached connection. */
export function resetGoalEngine(): void {
  for (const reset of resetters) reset();
}
