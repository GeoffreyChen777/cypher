/**
 * Subagents on an Antigravity chat (N5; docs/design/antigravity.md "Cypher's tools on agy",
 * runtimes.md §6.4): the ONE shared `subagent` tool (tools/subagent.ts, the definition Pi's
 * extension and the Claude driver use) with this runtime's host wiring, offered through the
 * driver's Cypher MCP server (`mcp_cypher_subagent`). agy's own `invoke_subagent` stays denied
 * by the hook (R5): a subagent is a Cypher child chat, started on the engine's socket
 * (`StartSubagent`, the env the engine gives every runtime: CYPHER_ENGINE_SOCKET, CYPHER_CHAT_ID,
 * CYPHER_ENGINE_CLIENT_MODULE). A child run gets the child's messaging tools, as on Pi and Claude.
 *
 * Parity with the Claude adapter (claude-driver/subagents.ts):
 * - Background runs default to async on agy (staying clear of agy's 3-minute MCP tools/call cap).
 * - The background runs' outbox and `/orchestrate` state persist in the chat's sidecar
 *   (`agy-runtime/<chat>/sidecar.jsonl`), recovered after the first prompt (`started`).
 * - `/orchestrate`, `/subagents`, `/subagent-status`, `/subagent-retry` are answered directly
 *   through the shared feature (`command`).
 * - The delegation prompt section (`promptSection`) is included at session start, and mid-session
 *   `/orchestrate` toggles reach the model via a `<system-reminder>` note (`note`) tracked by
 *   `DELEGATION_GIVEN_ENTRY` in the sidecar.
 * - No parent model is passed from here: the engine starts a child whose call and profile name no
 *   model where its parent runs (`child_launch`), holding it to its profile's tools.
 */
import type { CypherTool } from "../tools/tool.ts";
import { childMessagingTools } from "../tools/subagent-messages.ts";
import {
  delegationSection,
  isChildRun,
  ORCHESTRATOR_PROMPT_MARKER,
  orchestratorMode,
  subagents,
} from "../tools/subagent.ts";
import type { CommandReply, Subagents } from "../tools/subagent.ts";
import { subagentStatusEvent } from "../tools/subagent-status.ts";
import { DELEGATION_GIVEN_ENTRY, delegationNote } from "../claude-driver/subagents.ts";
import type { Driver, StartConfig } from "./driver.ts";
import { AGY_CYPHER_INPUT_DEFAULTS } from "./tool-kinds.ts";

export { DELEGATION_GIVEN_ENTRY, delegationNote };

export interface AgySubagentsOptions {
  /** Where the profiles are: the Runtime's built-in ones, then the owner's. */
  agentDirs: () => string[];
  /** The driver's stdout (the inspector's board events). */
  write: (frame: object) => void;
  /** The run's env; else the process's. */
  env?: NodeJS.ProcessEnv;
  /** Tests: the engine's client, a fixed channel root, run ids. */
  connect?: Parameters<typeof subagents>[0]["connect"];
  messageRoot?: string;
  mint?: () => string;
}

export interface AgySubagents {
  readonly child: boolean;
  readonly feature: Subagents | undefined;
  tools(config: StartConfig, driver: Driver): CypherTool<any, any>[];
  started(driver: Driver): void;
  promptSection(driver: Driver): string | undefined;
  note(driver: Driver): string | undefined;
  command(name: string, args: string, driver: Driver): CommandReply | undefined;
  hasBackgroundActivity(): boolean;
  closed(): void;
}

type Entry = { type?: unknown; customType?: unknown; data?: unknown };

function givenMode(entries: readonly unknown[]): boolean | undefined {
  let given: boolean | undefined;
  for (const entry of entries as Entry[]) {
    const data = entry?.data as { orchestrate?: unknown } | undefined;
    if (entry?.type === "custom" && entry.customType === DELEGATION_GIVEN_ENTRY && typeof data?.orchestrate === "boolean") given = data.orchestrate;
  }
  return given;
}

export function agySubagents(options: AgySubagentsOptions): AgySubagents {
  const env = options.env ?? process.env;
  const child = isChildRun(env);
  let feature: Subagents | undefined;
  let started: boolean | undefined;
  const entries = (driver: Driver) => driver.chatHost?.transcript() ?? [];

  return {
    child,
    get feature() {
      return feature;
    },
    tools(config, driver) {
      // A child delegates no further (as on Pi and Claude): it gets the messaging channel only.
      if (child) return childMessagingTools();
      // A run locked to a tool list that omits `subagent` (one-shot helper runs, restricted profiles)
      // starts no subagent router and gets no delegation prompt section.
      if (Array.isArray(config.tools) && !config.tools.includes("subagent")) return [];
      feature = subagents({
        agentDirs: options.agentDirs,
        cwd: () => config.cwd,
        // A background result: into the chat as a prompt of its own (a steer when a turn is open).
        deliver: (text) => driver.deliver(text),
        // agy cuts every MCP call at 3 minutes (tool-kinds.ts AGY_MCP_CALL_CAP_MS; ACP has no timeout field and agy is not
        // modified): a subagent runs in the background unless the call says async=false (owner, 12 Dec).
        // The subagent tool's description says so on agy (AGY_CAP_NOTES.subagent, via tools/list).
        backgroundByDefault: AGY_CYPHER_INPUT_DEFAULTS.subagent!.async === true,
        inject: (message) => {
          if (!driver.deliver(message.content)) throw new Error("The parent chat is closing.");
        },
        store: { entries: () => entries(driver), append: (type, data) => driver.chatHost?.appendEntry(type, data) },
        status: (text) => options.write({ type: "event", event: subagentStatusEvent(text) }),
        onBackgroundActivity: (active) => driver.setBackgroundActivity?.("subagents", active),
        env,
        ...(options.connect ? { connect: options.connect } : {}),
        ...(options.messageRoot !== undefined ? { messageRoot: options.messageRoot } : {}),
        ...(options.mint ? { mint: options.mint } : {}),
      });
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
      if (now === told) {
        if (given === undefined) driver.chatHost.appendEntry(DELEGATION_GIVEN_ENTRY, { orchestrate: told });
        return undefined;
      }
      driver.chatHost.appendEntry(DELEGATION_GIVEN_ENTRY, { orchestrate: now });
      return delegationNote(now);
    },
    command: (name, args) => feature?.command(name, args),
    hasBackgroundActivity: () => feature?.hasBackgroundActivity() ?? false,
    closed() {
      feature?.shutdown();
    },
  };
}
