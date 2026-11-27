/**
 * Subagents on Pi: the Pi adapter of the shared Cypher `subagent` tool (docs/design/runtimes.md
 * §6.4, D5, §15.15). Every run is a Cypher child chat; the tool, its profiles and model options,
 * the background outbox, the inspector's board, the messaging channel, the delegation section and
 * the commands' text are the shared module's (`../tools/subagent.ts` and its siblings), the same
 * the Claude driver registers through `../tools/sdk.ts`. This file only wires them to Pi: the
 * tools through `registerPiTools`, the board to `ctx.ui.setStatus`, the outbox to the session's
 * custom entries and `sendMessage`, the section to `before_agent_start`, the commands to
 * `registerCommand`.
 *
 * It replaces pi-agent-squad 0.9.0 and its four Cypher patches (cypher-host, model-options,
 * permission-tool, prompt-options) and keeps their names on disk: the session entries
 * `agent-squad-task-state` and `orchestrator-mode`, the messages `pi_subagent_background_event`
 * and `pi_message_request`, the env `PI_SUBAGENT_*`. A chat's runs recorded by pi-agent-squad
 * are read and recovered as before. Not kept: pi-agent-squad's terminal UI (its widget, overlay
 * and message renderers; Cypher runs Pi in RPC mode), its local child processes (the fallback
 * when the engine could not host a run, and the resident pool answering messages to an agent with
 * no live run): every subagent is a Cypher child chat.
 *
 * In a child chat (`PI_SUBAGENT_ROLE=child`) only the child's messaging tools are registered: a
 * child never delegates further (no `subagent`, no delegation section), as before.
 */
import { join } from "node:path";
import { getAgentDir } from "@earendil-works/pi-coding-agent";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

import { registerPiTools } from "../tools/pi.ts";
import { childMessagingTools } from "../tools/subagent-messages.ts";
import { piStatusSink } from "../tools/subagent-status.ts";
import { hasResultDelivery, BACKGROUND_EVENT_TYPE } from "../tools/subagent-tasks.ts";
import { agentsText, bundledAgentsDir, delegationSection, discoverAgents, isChildRun, ORCHESTRATOR_MODE_ENTRY, orchestrateCommand, subagents, SUBAGENT_THINKING_LEVELS, updateAgentConfig } from "../tools/subagent.ts";
import type { SubagentContext } from "../tools/subagent.ts";

type ModelContext = Pick<ExtensionContext, "model" | "modelRegistry"> & { scopedModels?: ReadonlyArray<{ model?: { provider?: string; id?: string } }> };

/** pi-agent-squad's `availableModelIds`: the scoped models, else the authenticated registry. */
function availableModelIds(ctx: ModelContext): string[] {
  const scoped = ctx.scopedModels;
  if (Array.isArray(scoped) && scoped.length > 0) return scoped.map((e) => (e.model?.provider && e.model?.id ? `${e.model.provider}/${e.model.id}` : "")).filter(Boolean);
  return (ctx.modelRegistry?.getAvailable?.() ?? []).map((m) => (m.provider && m.id ? `${m.provider}/${m.id}` : "")).filter(Boolean);
}

/** Every `provider/id` this session could launch: the scoped models and the authenticated registry (model-options patch). */
function launchableModelIds(ctx: ModelContext): string[] {
  const ids = new Set(availableModelIds(ctx));
  for (const m of ctx.modelRegistry?.getAvailable?.() ?? []) if (m.provider && m.id) ids.add(`${m.provider}/${m.id}`);
  return [...ids];
}

/** What one call knows of the parent, from Pi's context. */
function contextOf(ctx: ExtensionContext): SubagentContext {
  return {
    cwd: ctx.cwd,
    parentModel: ctx.model?.provider && ctx.model?.id ? `${ctx.model.provider}/${ctx.model.id}` : undefined,
    models: launchableModelIds(ctx as ModelContext),
  };
}

export const agentDirs = () => [bundledAgentsDir(), join(getAgentDir(), "agents")];

export default function cypherSubagents(pi: ExtensionAPI): void {
  if (isChildRun()) {
    registerPiTools(pi, childMessagingTools(), () => undefined);
    return;
  }

  let session: ExtensionContext | undefined;
  const branch = () => (session?.sessionManager?.getBranch?.() ?? []) as readonly unknown[];
  const feature = subagents({
    agentDirs,
    context: (chat) => chat as SubagentContext,
    // A finished background run's message: a steer into a running turn, a turn of its own when idle.
    deliver: (_text, message) => {
      pi.sendMessage({ customType: BACKGROUND_EVENT_TYPE, content: message.text, display: true, details: message.details }, { triggerTurn: true, deliverAs: "steer" });
    },
    // A running child's message to the parent: a turn, so the model can answer it.
    inject: (message) => pi.sendMessage(message, { triggerTurn: true }),
    store: {
      entries: branch,
      append: (type, data) => pi.appendEntry(type, data),
      delivered: (deliveryId) => hasResultDelivery(branch(), deliveryId),
    },
  });
  registerPiTools(pi, [feature.tool, ...feature.messagingTools()], contextOf);

  let recovered = false;
  pi.on("session_start", (event, ctx) => {
    session = ctx;
    recovered = false;
    feature.start({ id: ctx.sessionManager?.getSessionId?.() ?? (event as { sessionId?: string }).sessionId ?? "ephemeral", status: piStatusSink(ctx) });
  });
  pi.on("session_shutdown", () => {
    feature.shutdown();
    session = undefined;
  });

  // The outbox, once the first turn of this process runs (as on the Claude runtime, after the
  // owner's prompt): owed results follow the owner's words as a steer, never a turn of their own
  // ahead of them.
  pi.on("agent_start", (_event, ctx) => {
    session = ctx;
    if (recovered) return;
    recovered = true;
    void feature.recover();
  });

  pi.on("before_agent_start", (event, ctx) => {
    const section = delegationSection(ctx.sessionManager?.getEntries?.() ?? [], event.systemPrompt);
    if (!section) return;
    return appendSystemPromptSection(event as never, section);
  });

  pi.registerCommand("orchestrate", {
    description: "Enable/disable adaptive subagent delegation (on|off|status, default off)",
    handler: async (args, ctx) => {
      const { text, entry } = orchestrateCommand(args, ctx.sessionManager?.getEntries?.() ?? []);
      if (entry) {
        try {
          pi.appendEntry(ORCHESTRATOR_MODE_ENTRY, entry);
        } catch {
          /* ignore */
        }
      }
      ctx.ui.notify(text, "info");
    },
  });

  pi.registerCommand("subagents", {
    description: "List available subagents",
    handler: async (_args, ctx) => {
      ctx.ui.notify(agentsText(discoverAgents(agentDirs())), "info");
    },
  });

  pi.registerCommand("subagent-config", {
    description: "Configure a subagent (model / thinking) via interactive menu",
    handler: async (_args, ctx) => {
      const agents = discoverAgents(agentDirs());
      if (agents.length === 0) {
        ctx.ui.notify("No subagents found", "info");
        return;
      }
      const agentName = await ctx.ui.select("Select subagent:", agents.map((a) => a.name));
      if (!agentName) return;
      const field = await ctx.ui.select(`Configure ${agentName}:`, ["model", "thinking"]);
      if (!field) return;
      if (field === "thinking") {
        const level = await ctx.ui.select(`Thinking level for ${agentName}:`, [...SUBAGENT_THINKING_LEVELS]);
        if (!level) return;
        if (!updateAgentConfig(agentDirs(), agentName, "thinking", level)) {
          ctx.ui.notify(`No built-in agent named "${agentName}"`, "warning");
          return;
        }
        ctx.ui.notify(`Subagent ${agentName}: thinking -> ${level}`, "info");
      } else {
        const choices = availableModelIds(ctx as ModelContext);
        if (choices.length === 0) {
          ctx.ui.notify("No models available", "warning");
          return;
        }
        const model = await ctx.ui.select(`Model for ${agentName}:`, choices);
        if (!model) return;
        if (!updateAgentConfig(agentDirs(), agentName, "model", model)) {
          ctx.ui.notify(`No built-in agent named "${agentName}"`, "warning");
          return;
        }
        ctx.ui.notify(`Subagent ${agentName}: model -> ${model}`, "info");
      }
    },
  });

  pi.registerCommand("subagent-retry", {
    description: "Retry an interrupted, failed, or cancelled background task",
    getArgumentCompletions: (prefix: string) => {
      const items = feature
        .retryable()
        .map((state) => ({ value: state.runId, label: state.runId, description: `${state.address} · ${state.status}` }))
        .filter((item) => item.value.startsWith(prefix.trim()));
      return items.length > 0 ? items : null;
    },
    handler: async (args, ctx) => {
      session = ctx;
      const raw = Array.isArray(args) ? String(args[0] ?? "") : String(args ?? "");
      const { text, level } = feature.retry(raw.trim().split(/\s+/)[0] ?? "", contextOf(ctx));
      ctx.ui.notify(text, level);
    },
  });

  pi.registerCommand("subagent-status", {
    description: "Show live subagent tasks and current-branch task history",
    handler: async (_args, ctx) => {
      session = ctx;
      ctx.ui.notify(feature.statusText(), "info");
    },
  });
}

/**
 * The prompt-options patch: add a section through Pi's prompt options rather than replacing the
 * prompt. Pi shares these options across `before_agent_start` handlers and keeps them for the run,
 * so the section lands whichever extension loads first. Without options (an older Pi), or when an
 * earlier handler already forced a prompt that would ignore them, the section is appended to the
 * prompt itself.
 */
export function appendSystemPromptSection(
  event: { systemPrompt: string; systemPromptOptions?: { appendSystemPrompt?: string; forceSystemPrompt?: string } },
  section: string,
): { systemPrompt: string } | undefined {
  const options = event.systemPromptOptions;
  if (!options || options.forceSystemPrompt !== undefined) return { systemPrompt: event.systemPrompt + "\n\n" + section };
  options.appendSystemPrompt = options.appendSystemPrompt ? `${options.appendSystemPrompt}\n\n${section}` : section;
  return undefined;
}
