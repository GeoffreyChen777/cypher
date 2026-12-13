/**
 * Subagents on an Antigravity chat (N5; docs/design/antigravity.md "Cypher's tools on agy",
 * runtimes.md §6.4): the ONE shared `subagent` tool (tools/subagent.ts, the definition Pi's
 * extension and the Claude driver use) with this runtime's host wiring, offered through the
 * driver's Cypher MCP server (`mcp_cypher_subagent`). agy's own `invoke_subagent` stays denied
 * by the hook (R5): a subagent is a Cypher child chat, started on the engine's socket
 * (`StartSubagent`, the env the engine gives every runtime: CYPHER_ENGINE_SOCKET, CYPHER_CHAT_ID,
 * CYPHER_ENGINE_CLIENT_MODULE). A child run gets the child's messaging tools, as on Pi and Claude.
 *
 * Differences from the Claude adapter (claude-driver/subagents.ts), stated plainly:
 * - No parent model is passed from here: the engine starts a child whose call and profile name no
 *   model where its parent runs (agy-fixes-3, engine `child_launch`): an agy chat's child is an agy
 *   chat on the parent's model, held by this driver to its profile's tools (start config `tools`,
 *   policy-host.ts `agyProfileAllows`). A model the profile names runs on Pi, as before.
 * - The background runs' outbox lives in the driver's memory (ClaudeChatHost with no sidecar):
 *   a background result that finishes after this driver closed is not delivered on resume.
 * - `/orchestrate`, `/subagents` and the delegation prompt section are not wired (agy chats
 *   refuse unknown commands through the engine's table).
 */
import type { CypherTool } from "../tools/tool.ts";
import { childMessagingTools } from "../tools/subagent-messages.ts";
import { isChildRun, subagents } from "../tools/subagent.ts";
import { subagentStatusEvent } from "../tools/subagent-status.ts";
import type { Subagents } from "../tools/subagent.ts";
import type { Driver, StartConfig } from "./driver.ts";
import { AGY_CYPHER_INPUT_DEFAULTS } from "./tool-kinds.ts";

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
  closed(): void;
}

export function agySubagents(options: AgySubagentsOptions): AgySubagents {
  const env = options.env ?? process.env;
  const child = isChildRun(env);
  let feature: Subagents | undefined;
  return {
    child,
    get feature() {
      return feature;
    },
    tools(config, driver) {
      // A child delegates no further (as on Pi and Claude): it gets the messaging channel only.
      if (child) return childMessagingTools();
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
        store: { entries: () => driver.chatHost?.transcript() ?? [], append: (type, data) => driver.chatHost?.appendEntry(type, data) },
        status: (text) => options.write({ type: "event", event: subagentStatusEvent(text) }),
        env,
        ...(options.connect ? { connect: options.connect } : {}),
        ...(options.messageRoot !== undefined ? { messageRoot: options.messageRoot } : {}),
        ...(options.mint ? { mint: options.mint } : {}),
      });
      feature.start({ id: env.CYPHER_CHAT_ID || config.resume || "chat" });
      return [feature.tool, ...feature.messagingTools()];
    },
    closed() {
      feature?.shutdown();
    },
  };
}
