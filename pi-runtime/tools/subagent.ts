/**
 * `subagent` as a Cypher tool (docs/design/runtimes.md §6.4): a child chat the engine hosts,
 * started through `StartSubagent`, watched through `WatchAgentEvents` and stopped through
 * `QueueCommand`, by the same module the pi-agent-squad `cypher-host` patch installs on Pi
 * (`patches/pi-agent-squad-cypher-host/cypher-host.ts`, node builtins only). The model sees
 * pi-agent-squad 0.9.0's tool (with the model-options patch): the same parameters, and the
 * same result texts for a sync run, a background start and a background result.
 *
 * - The child's runtime follows its model, decided engine-side (the child's first run goes
 *   through the host's routing: a `claude-bridge/*` model, the Claude subscription's, becomes
 *   a native Claude chat, anything else runs on Pi). This tool passes the profile's or the call's
 *   model through as given and never names a runtime.
 * - Profiles are `agents/<name>.md` in pi-agent-squad's own `agents/` and the agent dir's
 *   `agents/` (a user file wins), parsed as pi-agent-squad parses them
 *   (crates/engine/src/pi/subagents.rs mirrors the same loader). Their `tools` go to the
 *   engine as written (Pi's names); the child's runtime maps them.
 * - Background (`async: true`): the call returns at once; the result comes back later as a
 *   message to the parent chat (`deliver`), with pi-agent-squad's text
 *   (`[background subagent done] …` / `[background subagent error] …`).
 * - `readOnly`, so Claude Code runs two subagent calls side by side (3b); it does not skip
 *   the policy.
 *
 * Not offered on Pi: Pi parents keep pi-agent-squad until after phase 4 (D5).
 */
import { randomUUID } from "node:crypto";
import { mkdirSync, readFileSync, readdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

import { CypherHostUnavailable, spawnCypherHostedSubagent } from "../patches/pi-agent-squad-cypher-host/cypher-host.ts";
import type { EngineClient, HostedResult } from "../patches/pi-agent-squad-cypher-host/cypher-host.ts";
import type { CypherTool, ToolResult } from "./tool.ts";

const DEFAULT_SUBAGENT_TIMEOUT_SECONDS = 6 * 60 * 60;
const MIN_SUBAGENT_TIMEOUT_SECONDS = 10;
const MAX_SUBAGENT_TIMEOUT_SECONDS = 3 * 24 * 60 * 60;
export const SUBAGENT_THINKING_LEVELS = ["off", "minimal", "low", "medium", "high", "xhigh", "max"] as const;
const LIMITS = { agent: 128, task: 64 * 1024, cwd: 4096, address: 256 };

export type AgentProfile = { name: string; description: string; readOnly?: boolean; tools?: string[]; model?: string; thinking?: string; systemPrompt: string; source: string };

export type SubagentArgs = { agent: string; task: string; cwd?: string; as?: string; readonly?: boolean; async?: boolean; timeoutSeconds?: number; model?: string; thinking?: string };

export interface SubagentDeps {
  /** Where profiles live, in order (a later one wins): pi-agent-squad's `agents/`, then `<agentDir>/agents`. */
  agentDirs(): string[];
  /** The parent's model as a Pi id (`provider/id`): a call that sets only `thinking` keeps it, as on Pi. */
  parentModel?(): string | undefined;
  /** A background run's result, as a message to the parent chat (a steer, or a new turn when
   *  idle). `false`: it could not be handed over (the driver is closing), so it stays owed. */
  deliver(text: string): boolean | void;
  /** The chat's durable entries (the Claude chat's sidecar, as a Pi session's custom entries):
   *  where background runs are recorded so that their results outlive the driver (the outbox). */
  store?: TaskStore;
  env?: NodeJS.ProcessEnv;
  connect?: () => Promise<EngineClient>;
  /** The messaging-channel root StartSubagent records (pi-agent-squad's `messageRoot`). */
  messageRoot?: string;
  mint?: () => string;
}

function parseFrontmatter(content: string): { frontmatter: Record<string, string>; body: string } {
  const match = content.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n?([\s\S]*)$/);
  if (!match) return { frontmatter: {}, body: content };
  const frontmatter: Record<string, string> = {};
  for (const line of (match[1] ?? "").split("\n")) {
    const idx = line.indexOf(":");
    if (idx <= 0) continue;
    const key = line.slice(0, idx).trim();
    const value = line
      .slice(idx + 1)
      .trim()
      .replace(/^["']|["']$/g, "");
    if (key) frontmatter[key] = value;
  }
  return { frontmatter, body: (match[2] ?? "").trim() };
}

const isSafeAgentName = (name: string) => /^[A-Za-z0-9_.-]+$/.test(name) && name !== "." && name !== ".." && name !== "main";

/** pi-agent-squad's `discoverAgents`: every directory's `*.md` profiles, a later directory winning by name. */
export function discoverAgents(dirs: readonly string[]): AgentProfile[] {
  const byName = new Map<string, AgentProfile>();
  for (const dir of dirs) {
    let entries;
    try {
      entries = readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const entry of entries) {
      if (!entry.isFile() || !entry.name.endsWith(".md")) continue;
      let content: string;
      try {
        content = readFileSync(join(dir, entry.name), "utf-8");
      } catch {
        continue;
      }
      const { frontmatter, body } = parseFrontmatter(content);
      if (!frontmatter.name || !frontmatter.description || !isSafeAgentName(frontmatter.name)) continue;
      const tools = frontmatter.tools
        ?.split(",")
        .map((tool) => tool.trim())
        .filter(Boolean);
      byName.set(frontmatter.name, {
        name: frontmatter.name,
        description: frontmatter.description,
        readOnly: frontmatter.readonly?.toLowerCase() === "true" || frontmatter.access?.toLowerCase() === "read-only",
        tools: tools && tools.length > 0 ? tools : undefined,
        model: frontmatter.model || undefined,
        thinking: frontmatter.thinking || undefined,
        systemPrompt: body,
        source: dir,
      });
    }
  }
  return [...byName.values()];
}

/**
 * pi-agent-squad's `resolveLaunchAgent` (model-options patch) without a model registry: a
 * requested model must be `provider/model` (Pi's rule when it has no registry to check
 * against; the engine and the child's runtime resolve it), a thinking level must be one of
 * Pi's, and a thinking-only request keeps the parent's model.
 */
export function resolveLaunchAgent(agent: AgentProfile, params: { model?: string; thinking?: string }, parentModel: string | undefined): { agent: AgentProfile } | { error: string } {
  const requestedModel = params.model?.trim();
  const requestedThinking = params.thinking?.trim().toLowerCase();
  if (!requestedModel && !requestedThinking) return { agent };
  let model = agent.model;
  if (requestedModel) {
    if (!/^[^/\s]+\/\S+$/.test(requestedModel)) return { error: `Model "${requestedModel}" must be given as provider/model.` };
    model = requestedModel;
  }
  let thinking = agent.thinking;
  if (requestedThinking) {
    if (!(SUBAGENT_THINKING_LEVELS as readonly string[]).includes(requestedThinking)) {
      return { error: `Unknown thinking level "${params.thinking}". Use one of: ${SUBAGENT_THINKING_LEVELS.join(", ")}` };
    }
    thinking = requestedThinking;
    if (!model && parentModel) model = parentModel;
  }
  return { agent: { ...agent, model, thinking } };
}

/** pi-agent-squad's `getFinalOutput`. */
export function finalOutput(messages: HostedResult["messages"]): string {
  let out = "";
  for (const message of messages) {
    if (message.role !== "assistant") continue;
    const content = message.content;
    if (Array.isArray(content)) {
      for (const block of content as { type?: string; text?: string }[]) if (block.type === "text" && block.text) out += block.text;
    } else if (typeof content === "string") out += content;
  }
  return out.trim();
}

const text = (value: string, details?: unknown): ToolResult => ({ content: [{ type: "text", text: value }], details });
const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error));

/**
 * The background runs' outbox (docs/design/runtimes.md §6.4, §15.9), after pi-agent-squad's
 * recovery outbox (`task-state.ts`, `task-delivery.ts`, `task-recovery.ts`): every background
 * run is recorded in the parent chat's durable entries as pi-agent-squad's
 * `agent-squad-task-state` entry (its `PersistedTaskState` v1, append-only, the newest entry of
 * a run winning, `deliveryId` = `agent-squad-result:<runId>`, `resultInjected`), plus the child
 * chat's id. When the driver closes before a result has been handed over (D9's idle close, Stop,
 * a crash), the next driver of the chat finds it there at start: a finished run's result is
 * delivered then, and a run still recorded as running is watched again through the engine
 * (`WatchAgentEvents` replays the child chat's journal, so a child that finished in between is
 * seen finished). A result is handed over once: `resultInjected` is recorded as soon as the
 * driver took it.
 *
 * Unlike pi-agent-squad, a run whose owner ended is not given up as `interrupted`: the child is
 * an engine chat and lives on after the parent's process, so it is watched again; only a run
 * that never got its child chat is marked `interrupted` (nothing to watch).
 */
export const TASK_STATE_ENTRY = "agent-squad-task-state";
export const TASK_RESULT_DELIVERY_PREFIX = "agent-squad-result:";
/** pi-agent-squad's `TASK_STATE_LIMITS.resultSummary`. */
const RESULT_LIMIT = 32 * 1024;

export interface TaskState {
  version: 1;
  runId: string;
  address: string;
  agent: string;
  task: string;
  cwd: string;
  readOnly: boolean;
  mode: "async";
  status: "starting" | "running" | "completed" | "failed" | "cancelled" | "interrupted";
  startedAt: number;
  updatedAt: number;
  endedAt?: number;
  timeoutAt?: number;
  /** The message the parent is owed (completed: the result; failed: the error). */
  resultSummary?: string;
  error?: string;
  deliveryId?: string;
  resultInjected?: boolean;
  ownerRuntimeId: string;
  /** Cypher's addition: the child chat to watch again. */
  childChatId?: string;
}

export interface TaskStore {
  entries(): readonly { type?: string; customType?: string; data?: unknown }[];
  append(type: string, data: unknown): void;
}

/** The newest state of every run in `entries` (pi-agent-squad's `reconstructTaskStates`). */
export function taskStates(entries: readonly { customType?: string; data?: unknown }[]): Map<string, TaskState> {
  const states = new Map<string, TaskState>();
  for (const entry of entries) {
    if (entry?.customType !== TASK_STATE_ENTRY) continue;
    const data = entry.data as TaskState | undefined;
    if (!data || data.version !== 1 || typeof data.runId !== "string" || !data.runId || typeof data.status !== "string") continue;
    states.set(data.runId, data);
  }
  return states;
}

const clip = (text: string) => (Buffer.byteLength(text) <= RESULT_LIMIT ? text : `${Buffer.from(text).subarray(0, RESULT_LIMIT - 64).toString("utf8").replace(/\uFFFD$/, "")}\n… (cut: the whole result is in the subagent's chat)`);

/** pi-agent-squad's background result texts for one finished run. */
export function backgroundMessage(agent: string, runId: string, result: Pick<HostedResult, "messages" | "exitCode" | "stopReason" | "errorMessage" | "stderr">): { ok: boolean; text: string } {
  const short = runId.slice(0, 8);
  const output = finalOutput(result.messages) || "(no text output)";
  const failure = result.exitCode !== 0 ? result.errorMessage || result.stderr || `process exited with code ${result.exitCode}` : result.stopReason === "error" ? result.errorMessage || "subagent reported an error" : "";
  const cancelled = result.exitCode === 124 || result.stopReason === "aborted" || /\b(?:timed out|cancelled|canceled|aborted)\b/i.test(result.errorMessage ?? "");
  const completed = result.exitCode === 0 && result.stopReason !== "error" && result.stopReason !== "aborted";
  return completed
    ? { ok: true, text: `[background subagent done] Subagent ${agent} done (run ${short})\n\n--- result ---\n${output}` }
    : { ok: false, text: `[background subagent error] ${agent} (run ${short}): ${failure || result.errorMessage || `Subagent ${cancelled ? "cancelled" : "failed"}.`}` };
}

/** The engine's client from the run's env, as the cypher-host module connects. */
async function connectFromEnv(env: NodeJS.ProcessEnv): Promise<EngineClient> {
  const module = env.CYPHER_ENGINE_CLIENT_MODULE;
  if (!module || !env.CYPHER_ENGINE_SOCKET) throw new Error("the Cypher engine is not reachable from this run");
  const loaded = await import(pathToFileURL(module).href);
  return await loaded.connectEngine({ socketPath: env.CYPHER_ENGINE_SOCKET });
}

/**
 * A child chat's first run, watched again from its journal: the result as cypher-host makes it
 * of the terminal event. `undefined`: the stream ended without one (watched again next time).
 */
export async function watchChild(client: EngineClient, childChatId: string, signal?: AbortSignal): Promise<Pick<HostedResult, "messages" | "exitCode" | "stopReason" | "errorMessage" | "stderr"> | undefined> {
  for (let attempt = 0; attempt < 3 && !signal?.aborted; attempt++) {
    let text = "";
    let lastError: string | undefined;
    try {
      for await (const event of client.subscribe("WatchAgentEvents", { chatId: childChatId }, { signal })) {
        if (event?.type === "textDelta" && typeof event.text === "string") text += event.text;
        else if (event?.type === "error" && typeof event.message === "string") lastError = event.message;
        else if (event?.type === "done") {
          const answer = typeof event.result === "string" && event.result ? event.result : text;
          const messages = answer ? [{ role: "assistant", content: [{ type: "text", text: answer }] }] : [];
          const status = String(event.status ?? "completed");
          if (status === "errored") return { messages, exitCode: 0, stopReason: "error", errorMessage: (typeof event.error === "string" && event.error) || lastError || "subagent reported an error", stderr: "" };
          if (status === "interrupted") return { messages, exitCode: 130, stopReason: "aborted", errorMessage: "Subagent was aborted from its Cypher session", stderr: "" };
          return { messages, exitCode: 0, stopReason: "stop", stderr: "" };
        }
      }
    } catch {
      if (signal?.aborted) return undefined;
    }
    await new Promise((resolve) => setTimeout(resolve, 500).unref?.());
  }
  return undefined;
}

export const SUBAGENT_PARAMETERS = {
  type: "object",
  properties: {
    agent: { type: "string", maxLength: LIMITS.agent, description: "Subagent name" },
    task: { type: "string", maxLength: LIMITS.task, description: "Task description for the subagent" },
    cwd: { type: "string", maxLength: LIMITS.cwd, description: "Working directory for the subagent" },
    as: { type: "string", maxLength: LIMITS.address, description: "Optional unique runtime address for this run (for example actor-a); identity still comes from agent" },
    readonly: { type: "boolean", description: "Declare whether this run is read-only; used as orchestration metadata, not as a write sandbox" },
    async: { type: "boolean", description: "true=run in background without blocking (default false)" },
    timeoutSeconds: {
      type: "integer",
      minimum: MIN_SUBAGENT_TIMEOUT_SECONDS,
      maximum: MAX_SUBAGENT_TIMEOUT_SECONDS,
      description: `Task timeout in seconds. Omit unless the user explicitly requested a time; default ${DEFAULT_SUBAGENT_TIMEOUT_SECONDS}s (6 hours).`,
    },
    model: {
      type: "string",
      maxLength: 200,
      description: "Model for this run as provider/model (for example anthropic/claude-sonnet-5-5); a bare model id works when one provider offers it. Omit to use the agent's configured model.",
    },
    thinking: { type: "string", enum: [...SUBAGENT_THINKING_LEVELS], description: "Thinking level for this run. Omit to use the agent's configured level." },
  },
  required: ["agent", "task"],
};

/**
 * pi-agent-squad's description, less its last sentence: `send_message` / `reply_message`
 * (the messaging channel between a parent and its running children) are not tools of this
 * runtime, so the model is not told to use them.
 */
export const SUBAGENT_DESCRIPTION = [
  "Delegate a task to a subagent (isolated context, separate process).",
  "agent: logical subagent identity (defined in the agents directory, e.g. planner/reviewer/actor); task: task description; cwd: optional; as: optional unique runtime address for this process;",
  "async=true: run in background, return a runId immediately, inject the result into the conversation when done (non-blocking);",
  "async=false (default): wait synchronously for the result.",
  `timeoutSeconds: optional; omit unless the user explicitly requested a time. Default ${DEFAULT_SUBAGENT_TIMEOUT_SECONDS}s (6 hours), range ${MIN_SUBAGENT_TIMEOUT_SECONDS}-${MAX_SUBAGENT_TIMEOUT_SECONDS};`,
  "model / thinking: optional, for this run only; they replace the agent's configured model (provider/model) and thinking level. Omit to keep the agent's own;",
].join(" ");

export type SubagentTool = CypherTool<SubagentArgs, unknown> & {
  /**
   * The outbox at a driver's start (resume): every background result the chat is still owed is
   * delivered, and every run still recorded as running is watched again; each at most once per
   * driver. Resolves once everything owed has been handed over (tests; the driver does not wait).
   */
  recover(): Promise<void>;
};

export function subagentTool(deps: SubagentDeps): SubagentTool {
  const mint = deps.mint ?? (() => randomUUID());
  const env = deps.env ?? process.env;
  const connect = deps.connect ?? (() => connectFromEnv(env));
  const live = new Set<string>();
  /** This driver: a run another driver owned and left running is not being watched. */
  const ownerRuntimeId = randomUUID();
  const recovering = new Set<string>();
  let root: string | undefined = deps.messageRoot;
  const messageRoot = () => {
    if (!root) {
      root = join(tmpdir(), `cypher-claude-subagents-${typeof process.getuid === "function" ? process.getuid() : "user"}-${randomUUID()}`);
      mkdirSync(root, { recursive: true, mode: 0o700 });
    }
    return root;
  };
  const record = (state: TaskState, change: Partial<TaskState>): TaskState => {
    const next = { ...state, ...change, updatedAt: Date.now() };
    try {
      deps.store?.append(TASK_STATE_ENTRY, next);
    } catch (error) {
      process.stderr.write(`subagent: the background run could not be recorded: ${errorText(error)}\n`);
    }
    return next;
  };
  /** Hand a finished run's message over: recorded as owed first, then as injected once taken. */
  const handOver = (state: TaskState, message: { ok: boolean; text: string }): void => {
    const owed =
      (state.status === "completed" || state.status === "failed") && state.resultSummary
        ? state
        : record(state, message.ok ? { status: "completed", resultSummary: clip(message.text), endedAt: Date.now() } : { status: "failed", resultSummary: clip(message.text), error: clip(message.text), endedAt: Date.now() });
    if (deps.deliver(message.text) !== false) record(owed, { resultInjected: true });
  };
  const address = (agents: AgentProfile[], agent: AgentProfile, runId: string, requested?: string): string => {
    const chosen = requested?.trim() || `${agent.name}#${runId.slice(0, 8)}`;
    if ((requested && (!/^[A-Za-z0-9_.-]+$/.test(chosen) || chosen === "." || chosen === ".." || agents.some((candidate) => candidate.name === chosen))) || chosen === "main" || live.has(chosen)) {
      throw new Error(`Invalid or unavailable runtime address "${chosen}". Use a unique name matching [A-Za-z0-9_.-] that is not a logical agent name or "main".`);
    }
    return chosen;
  };
  const run = (agent: AgentProfile, args: SubagentArgs, runId: string, at: string, mode: "sync" | "async", toolUseId: string, signal: AbortSignal | undefined, timeoutMs: number, onChildChat?: (id: string) => void) =>
    spawnCypherHostedSubagent(
      { agent, task: args.task, address: at, cwd: args.cwd, messageRoot: messageRoot(), runId, childIndex: 0, signal, timeoutMs },
      { mode, ...(toolUseId ? { toolCallId: toolUseId } : {}), ...(onChildChat ? { onChildChat } : {}) },
      { env, ...(deps.connect ? { connect: deps.connect } : {}) },
    );

  async function recover(): Promise<void> {
    if (!deps.store) return;
    const work: Promise<void>[] = [];
    for (const state of taskStates(deps.store.entries()).values()) {
      if (state.mode !== "async" || state.resultInjected || recovering.has(state.runId)) continue;
      // This driver's own runs are still watched by it.
      if (state.ownerRuntimeId === ownerRuntimeId) continue;
      if ((state.status === "completed" || state.status === "failed") && state.resultSummary) {
        recovering.add(state.runId);
        handOver(state, { ok: state.status === "completed", text: state.resultSummary });
        continue;
      }
      if (state.status !== "starting" && state.status !== "running") continue;
      recovering.add(state.runId);
      if (!state.childChatId) {
        // The parent ended before the engine made the child: nothing ran, nothing to watch.
        record(state, { status: "interrupted", error: "Owning runtime ended before the subagent's chat was created.", endedAt: Date.now() });
        continue;
      }
      const owned = record(state, { ownerRuntimeId });
      work.push(
        (async () => {
          let client: EngineClient | undefined;
          try {
            client = await connect();
            const result = await watchChild(client, state.childChatId!);
            // Not seen to finish: left as it is, watched again by the next driver.
            if (result) handOver(owned, backgroundMessage(state.agent, state.runId, result));
          } catch (error) {
            process.stderr.write(`subagent: background run ${state.runId.slice(0, 8)} could not be watched again: ${errorText(error)}\n`);
          } finally {
            client?.close();
          }
        })(),
      );
    }
    await Promise.all(work);
  }

  return {
    recover,
    name: "subagent",
    label: "Subagent",
    description: SUBAGENT_DESCRIPTION,
    parameters: SUBAGENT_PARAMETERS,
    readOnly: true,
    runtimes: ["claude"],
    async handler(args, { signal, toolUseId, progress }) {
      const agents = discoverAgents(deps.agentDirs());
      const defined = agents.find((agent) => agent.name === args.agent);
      if (!defined) return text(`Unknown subagent "${args.agent}". Available: ${agents.map((agent) => agent.name).join(", ") || "none"}`);
      const launch = resolveLaunchAgent(defined, args, deps.parentModel?.());
      if ("error" in launch) return text(launch.error);
      const agent = launch.agent;
      const timeoutSeconds = Math.min(MAX_SUBAGENT_TIMEOUT_SECONDS, Math.max(MIN_SUBAGENT_TIMEOUT_SECONDS, args.timeoutSeconds ?? DEFAULT_SUBAGENT_TIMEOUT_SECONDS));
      const timeoutMs = timeoutSeconds * 1000;
      const runId = mint();
      let at: string;
      try {
        at = address(agents, agent, runId, args.as);
      } catch (error) {
        return args.async ? text(`Failed to start background subagent: ${errorText(error)}`) : text(errorText(error));
      }

      if (args.async) {
        live.add(at);
        const short = runId.slice(0, 8);
        const now = Date.now();
        // Recorded before the start: a driver that closes from here on leaves the run to the next one (the outbox).
        let state = record(
          { version: 1, runId, address: at, agent: agent.name, task: args.task, cwd: args.cwd ?? "", readOnly: Boolean(args.readonly), mode: "async", status: "starting", startedAt: now, updatedAt: now, timeoutAt: now + timeoutMs, deliveryId: `${TASK_RESULT_DELIVERY_PREFIX}${runId}`, resultInjected: false, ownerRuntimeId },
          {},
        );
        void run(agent, args, runId, at, "async", toolUseId, undefined, timeoutMs, (childChatId) => {
          state = record(state, { status: "running", childChatId });
        })
          .then((result) => handOver(state, backgroundMessage(agent.name, runId, result)))
          .catch((error) => handOver(state, { ok: false, text: `[background subagent error] ${agent.name} (run ${short}): ${errorText(error)}` }))
          .finally(() => live.delete(at));
        return text(
          `Started background subagent ${args.agent} at address ${at} (run ${short}). Send messages to that address to reach this exact process; the logical name ${args.agent} resolves to the newest active run.`,
          { mode: "async", runId, address: at },
        );
      }

      progress?.(text(`Starting ${args.agent} subagent...`));
      live.add(at);
      let result: HostedResult;
      try {
        result = await run(agent, args, runId, at, "sync", toolUseId, signal, timeoutMs);
      } catch (error) {
        // Nothing was started (CypherHostUnavailable) or the run was lost/aborted: Pi throws, so the call fails with the message.
        if (error instanceof CypherHostUnavailable) throw new Error(`Subagent ${args.agent} could not start: ${error.message}`);
        throw error;
      } finally {
        live.delete(at);
      }
      const output = finalOutput(result.messages);
      if (result.exitCode !== 0) return text(`Subagent ${args.agent} failed (exit ${result.exitCode}): ${result.stderr || result.errorMessage || "unknown error"}`, { result });
      if (result.stopReason === "error") return text(`Subagent ${args.agent} errored: ${result.errorMessage || "unknown error"}`, { result });
      return text(output || `(subagent ${args.agent} produced no text output)`, { result });
    },
  };
}
