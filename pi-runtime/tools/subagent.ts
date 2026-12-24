/**
 * `subagent` as a Cypher tool, one definition for both runtimes (docs/design/runtimes.md §6.4,
 * D5): a child chat the engine hosts, started through `StartSubagent`, watched through
 * `WatchAgentEvents` and stopped through `QueueCommand` (`subagent-host.ts`). The Pi adapter is
 * `extensions/cypher-subagents.ts`, the Claude driver's `claude-driver/runtime.ts`.
 *
 * Everything pi-agent-squad 0.9.0 and its four Cypher patches gave Pi lives here now (§15.15):
 *
 * - The model sees pi-agent-squad's tool, with the model-options patch: the same parameters, the
 *   same description (less its messaging sentence where the runtime has no channel), the same
 *   result texts for a sync run, a background start and a background result.
 * - Profiles: `agents/<name>.md` in the Runtime's `agents/` (the built-in planner, actor and
 *   reviewer, pi-agent-squad's) and the agent dir's `agents/` (a user file wins), parsed as
 *   pi-agent-squad parses them (crates/engine/src/pi/subagents.rs mirrors the same loader). Their
 *   `model`, `thinking`, `tools` and prompt go to `StartSubagent` as written; the child's runtime
 *   maps the tool names, and its first run is routed by its model like any run.
 * - Model options (the model-options patch): a run's `model` / `thinking` replace the profile's
 *   for that run only; a model is resolved against the parent's launchable models when the runtime
 *   has a registry (Pi), else it must be `provider/model`; a thinking-only call keeps the parent's
 *   model.
 * - Background runs (`async: true`) and their outbox: every run is recorded in the parent chat's
 *   entries as pi-agent-squad's `agent-squad-task-state` (`subagent-tasks.ts`), its result is owed
 *   until handed over, and the next process of the chat delivers what is owed and watches a run
 *   still recorded as running again (the child chat lives on; the engine replays its journal).
 * - The Subagents inspector's board (`cypher.subagents.v1`, `subagent-status.ts`) with each run's
 *   `childChatId`.
 * - The messaging channel between the parent and its running children (`subagent-messages.ts`):
 *   the router and the parent's `send_message` / `reply_message`, where the adapter gives it a way
 *   to put a child's message to the parent (`inject`).
 * - The delegation section of the parent's prompt (the prompt-options patch: the guard, or the
 *   orchestrator prompt after `/orchestrate on`) and the text of the `/subagents`,
 *   `/subagent-status`, `/subagent-retry` and `/orchestrate` commands.
 * - A child never delegates further: a child chat (`PI_SUBAGENT_ROLE=child`) is offered neither
 *   this tool nor the delegation section (`isChildRun`).
 *
 * `readOnly`, so Claude Code runs two subagent calls side by side (3b); it does not skip the
 * policy.
 */
import { randomUUID } from "node:crypto";
import { chmodSync, existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, realpathSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

import { CypherHostUnavailable, SUBAGENT_DETACHED, spawnCypherHostedSubagent } from "./subagent-host.ts";
import type { EngineClient, HostedResult } from "./subagent-host.ts";
import {
  ActiveRunRegistry,
  createMessageRouter,
  deadlockMessage,
  ensureChannelRoot,
  ENV_ROLE,
  MAIN_AGENT,
  mainMessagingTools,
  MessageWaitGraph,
  ROLE_CHILD,
  sweepMessageRoots,
  writeReply,
  channelDir,
  removeRequestFile,
} from "./subagent-messages.ts";
import type { ActiveRun, MessageRequest, MessageRouter, MessageRouterState, RoutedSession } from "./subagent-messages.ts";
import { CypherStatusPublisher } from "./subagent-status.ts";
import type { StatusSink } from "./subagent-status.ts";
import {
  backgroundMessage,
  boundTaskText,
  formatTaskStatus,
  isRetryableTaskStatus,
  isTerminalTaskStatus,
  reconstructTaskStates,
  resultDeliveryId,
  TASK_STATE_ENTRY,
  TASK_STATE_LIMITS,
  TASK_STATE_VERSION,
  validateLaunchText,
} from "./subagent-tasks.ts";
import type { BackgroundMessage, PersistedTaskState, PersistedTaskStatus } from "./subagent-tasks.ts";
import type { CypherTool, ToolCall, ToolResult } from "./tool.ts";
import { currentSessionContext, sessionEnv } from "../session-context.ts";

export { TASK_STATE_ENTRY, TASK_RESULT_DELIVERY_PREFIX, reconstructTaskStates as taskStates } from "./subagent-tasks.ts";
export type { BackgroundMessage, PersistedTaskState as TaskState } from "./subagent-tasks.ts";

const DEFAULT_SUBAGENT_TIMEOUT_SECONDS = 6 * 60 * 60;
const MIN_SUBAGENT_TIMEOUT_SECONDS = 10;
const MAX_SUBAGENT_TIMEOUT_SECONDS = 3 * 24 * 60 * 60;
export const SUBAGENT_THINKING_LEVELS = ["off", "minimal", "low", "medium", "high", "xhigh", "max"] as const;
/** How many model ids a refused `model` lists back. */
const MODEL_CHOICES_LISTED = 40;
/** A message to the parent from a child (pi-agent-squad's `INCOMING_MESSAGE_TYPE`). */
export const INCOMING_MESSAGE_TYPE = "pi_message_request";

/** Is this run a subagent's own chat? Then it delegates no further (no `subagent`, no delegation section). */
export function isChildRun(env: NodeJS.ProcessEnv = sessionEnv()): boolean {
  return env[ENV_ROLE] === ROLE_CHILD;
}

/** The Runtime's built-in profiles (`<runtime>/agents/`, beside `tools/`). */
export function bundledAgentsDir(): string {
  return join(dirname(fileURLToPath(import.meta.url)), "..", "agents");
}

// ============================================================================
// Profiles (pi-agent-squad's agents.ts)
// ============================================================================

export type AgentProfile = { name: string; description: string; readOnly?: boolean; tools?: string[]; model?: string; thinking?: string; systemPrompt: string; source: string };

export type SubagentArgs = { agent: string; task: string; cwd?: string; as?: string; readonly?: boolean; async?: boolean; timeoutSeconds?: number; model?: string; thinking?: string };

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

export const isSafeAgentName = (name: string) => /^[A-Za-z0-9_.-]+$/.test(name) && name !== "." && name !== ".." && name !== "main";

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

/** `/subagents`' text (pi-agent-squad's). */
/** The profile a run starts with: read-only when the profile or the call says so (a call only tightens it). */
export function withAccess(agent: AgentProfile, readOnly: boolean): AgentProfile {
  return readOnly && agent.readOnly !== true ? { ...agent, readOnly: true } : agent;
}

export function agentsText(agents: readonly AgentProfile[]): string {
  const lines = agents.map(
    (a) =>
      `- ${a.name}: ${a.description}${a.readOnly === true ? " [read-only]" : " [writer]"}${a.model ? ` (${a.model})` : ""}${a.thinking ? ` [thinking: ${a.thinking}]` : ""}${a.tools ? ` [tools: ${a.tools.join(",")}]` : ""}`,
  );
  return lines.length ? `Available subagents:\n${lines.join("\n")}` : "No subagents found";
}

/**
 * `/subagent-config`'s write (pi-agent-squad's `updateAgentConfig`): set a profile's `model` or
 * `thinking` line in a user-level copy (`dirs`' last, the agent dir's `agents/`), made from the
 * built-in (`dirs`' first) when there is no user file yet. `false`: no such profile, or the user
 * directory is not this user's.
 */
export function updateAgentConfig(dirs: readonly string[], agentName: string, key: "model" | "thinking", value: string): boolean {
  if (!isSafeAgentName(agentName) || dirs.length < 2) return false;
  const userDir = dirs[dirs.length - 1]!;
  const userFile = join(userDir, `${agentName}.md`);
  const builtinFile = join(dirs[0]!, `${agentName}.md`);
  const sourceFile = existsSync(userFile) ? userFile : builtinFile;
  if (!existsSync(sourceFile)) return false;
  try {
    let content = readFileSync(sourceFile, "utf-8");
    const frontmatter = content.match(/^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/);
    if (!frontmatter) return false;
    const header = frontmatter[1] ?? "";
    const lineRe = new RegExp(`^(${key}:).*$`, "m");
    const nextHeader = lineRe.test(header) ? header.replace(lineRe, `${key}: ${value}`) : `${header}\n${key}: ${value}`;
    content = `${content.slice(0, frontmatter.index!)}---\n${nextHeader.trim()}\n---${content.slice(frontmatter[0].length)}`;
    mkdirSync(userDir, { recursive: true, mode: 0o700 });
    chmodSync(userDir, 0o700);
    if (typeof process.getuid === "function" && lstatSync(userDir).uid !== process.getuid()) return false;
    const tempFile = `${userFile}.${process.pid}.${randomUUID().slice(0, 8)}.tmp`;
    try {
      writeFileSync(tempFile, content, { encoding: "utf-8", mode: 0o600 });
      renameSync(tempFile, userFile);
    } catch (error) {
      try {
        unlinkSync(tempFile);
      } catch {
        /* ignore cleanup failure */
      }
      throw error;
    }
    return true;
  } catch {
    return false;
  }
}

// ============================================================================
// Model options (the model-options patch)
// ============================================================================

/** What one call knows of the parent chat; each adapter fills what its runtime has. */
export interface SubagentContext {
  /** The chat's working directory (the default `cwd` of a run's record). */
  cwd?: string;
  /** The parent's model as a Pi id (`provider/id`). */
  parentModel?: string;
  /** Every `provider/id` the parent could launch (Pi: its scoped models and its authenticated registry). Empty or absent: no registry. */
  models?: readonly string[];
}

function listModelIds(ids: readonly string[]): string {
  if (ids.length === 0) return "none";
  const shown = ids.slice(0, MODEL_CHOICES_LISTED).join(", ");
  return ids.length > MODEL_CHOICES_LISTED ? `${shown}, … (${ids.length - MODEL_CHOICES_LISTED} more)` : shown;
}

/** A requested model as the `provider/id` it names, or why it names none. */
export function resolveRequestedModel(known: readonly string[], requested: string): { model: string } | { error: string } {
  if (known.length === 0) {
    // No registry to check against: take a full id as given.
    return /^[^/\s]+\/\S+$/.test(requested) ? { model: requested } : { error: `Model "${requested}" must be given as provider/model.` };
  }
  const wanted = requested.toLowerCase();
  const exact = known.find((id) => id === requested) ?? known.find((id) => id.toLowerCase() === wanted);
  if (exact) return { model: exact };
  const byId = known.filter((id) => id.slice(id.indexOf("/") + 1).toLowerCase() === wanted);
  if (byId.length === 1) return { model: byId[0]! };
  if (byId.length > 1) return { error: `Model "${requested}" is offered by several providers; use one of: ${byId.join(", ")}` };
  return { error: `Unknown model "${requested}". Available: ${listModelIds(known)}` };
}

/**
 * The profile a run launches with (pi-agent-squad's `resolveLaunchAgent`, model-options patch):
 * the definition, with the caller's model and thinking in place of its own. Without either it is
 * the definition itself.
 */
export function resolveLaunchAgent(agent: AgentProfile, params: { model?: string; thinking?: string }, context: Pick<SubagentContext, "parentModel" | "models"> = {}): { agent: AgentProfile } | { error: string } {
  const requestedModel = params.model?.trim();
  const requestedThinking = params.thinking?.trim().toLowerCase();
  if (!requestedModel && !requestedThinking) return { agent };
  let model = agent.model;
  if (requestedModel) {
    const resolved = resolveRequestedModel(context.models ?? [], requestedModel);
    if ("error" in resolved) return resolved;
    model = resolved.model;
  }
  let thinking = agent.thinking;
  if (requestedThinking) {
    if (!(SUBAGENT_THINKING_LEVELS as readonly string[]).includes(requestedThinking)) {
      return { error: `Unknown thinking level "${params.thinking}". Use one of: ${SUBAGENT_THINKING_LEVELS.join(", ")}` };
    }
    thinking = requestedThinking;
    // A child's thinking level needs a model beside it: keep the caller's.
    if (!model && context.parentModel) model = context.parentModel;
  }
  return { agent: { ...agent, model, thinking } };
}

// ============================================================================
// The delegation section (the prompt-options patch) and /orchestrate
// ============================================================================

export const ORCHESTRATOR_MODE_ENTRY = "orchestrator-mode";
export const ORCHESTRATOR_PROMPT_MARKER = "# You are the Orchestrator";
export const SUBAGENT_USAGE_DISABLED_GUARD = [
  "# Subagent Usage Policy: Automatic Delegation Disabled",
  "",
  "Automatic subagent delegation has been explicitly disabled for this session.",
  "Do not use subagents unless the user's current request explicitly asks you to use, call, spawn, delegate to, or communicate with one.",
  "",
  "When the user has not explicitly requested subagent involvement:",
  "- Do not call the `subagent` tool.",
  "- Do not call `send_message` to contact or assign work to a subagent.",
  "- Do not initiate or continue a planner/actor/reviewer workflow.",
  "- Perform the task yourself using the normal tools available to the main agent.",
  "",
  "The user can still explicitly request any combination of planner, actor, or reviewer while automatic delegation is disabled.",
].join("\n");

let orchestratorPromptCache: string | undefined;
/** pi-agent-squad's `orchestrator.md` (`subagent-orchestrator.md` beside this file), frontmatter stripped. */
export function orchestratorPrompt(): string {
  if (orchestratorPromptCache !== undefined) return orchestratorPromptCache;
  orchestratorPromptCache = "";
  try {
    const content = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "subagent-orchestrator.md"), "utf-8");
    const match = content.match(/^---\r?\n[\s\S]*?\r?\n---\r?\n?([\s\S]*)$/);
    orchestratorPromptCache = (match ? match[1]! : content).trim();
  } catch {
    /* no prompt: nothing appended */
  }
  return orchestratorPromptCache;
}

type Entry = { type?: unknown; customType?: unknown; data?: unknown };

/** The chat's adaptive-orchestration flag: its last `/orchestrate on|off` (off when never set). */
export function orchestratorMode(entries: readonly unknown[]): boolean {
  let enabled = false;
  for (const entry of entries as Entry[]) {
    const data = entry?.data as { enabled?: unknown } | undefined;
    if (entry?.type === "custom" && entry.customType === ORCHESTRATOR_MODE_ENTRY && typeof data?.enabled === "boolean") enabled = data.enabled;
  }
  return enabled;
}

/**
 * The section a parent's prompt gets: the orchestrator prompt with orchestration on (once: a
 * prompt that already carries it, from `--append-system-prompt`, gets nothing), else the guard.
 */
export function delegationSection(entries: readonly unknown[], systemPrompt: string): string | undefined {
  const already = systemPrompt.includes(ORCHESTRATOR_PROMPT_MARKER);
  if (orchestratorMode(entries) || already) return already ? undefined : orchestratorPrompt() || undefined;
  return SUBAGENT_USAGE_DISABLED_GUARD;
}

/** The section a chat's prompt ends with: none in a child chat, which never delegates (`isChildRun`). */
export function chatDelegationSection(entries: readonly unknown[], systemPrompt: string, env: NodeJS.ProcessEnv = sessionEnv()): string | undefined {
  return isChildRun(env) ? undefined : delegationSection(entries, systemPrompt);
}

/**
 * The subagents' commands, as Pi registers them (name, description; pi-agent-squad's). `answered`:
 * the feature's `command` answers it on every runtime (the Claude host lists these for native
 * chats, `protocol/vectors/chat-controls-v1.json` `nativeCommands`); `/subagent-config` is Pi's
 * alone, an interactive menu through Pi's dialogs.
 */
export const SUBAGENT_COMMANDS: readonly { name: string; description: string; answered: boolean }[] = [
  { name: "orchestrate", description: "Enable/disable adaptive subagent delegation (on|off|status, default off)", answered: true },
  { name: "subagents", description: "List available subagents", answered: true },
  { name: "subagent-config", description: "Configure a subagent (model / thinking) via interactive menu", answered: false },
  { name: "subagent-retry", description: "Retry an interrupted, failed, or cancelled background task", answered: true },
  { name: "subagent-status", description: "Show live subagent tasks and current-branch task history", answered: true },
];

/** What a command tells the owner (Pi: `ctx.ui.notify(text, level)`). */
export type CommandReply = { text: string; level: "info" | "warning" | "error" };

/** `/orchestrate on|off|status`: what to tell the owner, and the entry to record (none for `status`). */
export function orchestrateCommand(args: unknown, entries: readonly unknown[]): { text: string; entry?: { enabled: boolean } } {
  const first = Array.isArray(args) ? (args[0] ?? "on") : (String(args ?? "on").trim().split(/\s+/)[0] ?? "on");
  const arg = (String(first) || "on").toLowerCase();
  if (arg === "status") {
    return {
      text: orchestratorMode(entries)
        ? "Adaptive orchestration: ON (main decides whether and how to delegate; use /orchestrate off to disable automatic delegation)"
        : "Adaptive orchestration: OFF (subagents require an explicit user request; use /orchestrate on to restore main-agent discretion)",
    };
  }
  const enabled = arg !== "off";
  return {
    text: enabled
      ? "Adaptive orchestration enabled — main will decide whether to work directly or delegate to any useful combination of specialists"
      : "Adaptive orchestration disabled — subagents now require an explicit user request",
    entry: { enabled },
  };
}

// ============================================================================
// Results
// ============================================================================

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

type RunOutcome = Pick<HostedResult, "messages" | "exitCode" | "stopReason" | "errorMessage" | "stderr"> & { model?: string };

const text = (value: string, details?: unknown): ToolResult => ({ content: [{ type: "text", text: value }], details });
/** A call that did not do what it was asked: the same text, flagged so every runtime's row reads it as failed (Pi's `isError`, MCP's, the SDK's). */
const failed = (value: string, details?: unknown): ToolResult => ({ ...text(value, details), isError: true });
const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error));

/** The engine's client from the run's env. */
async function connectFromEnv(env: NodeJS.ProcessEnv): Promise<EngineClient> {
  const module = env.CYPHER_ENGINE_CLIENT_MODULE;
  if (!module || !env.CYPHER_ENGINE_SOCKET) throw new Error("the Cypher engine is not reachable from this run");
  const loaded = await import(pathToFileURL(module).href);
  return await loaded.connectEngine({ socketPath: env.CYPHER_ENGINE_SOCKET });
}

/** How long a recovered run's timeout waits for the engine to take the child's interrupt. */
const RECOVERED_INTERRUPT_TIMEOUT_MS = 10_000;

/** A recovered run stopped at its recorded time limit: what subagent-host.ts returns on a timeout. */
function recoveredTimeout(state: PersistedTaskState): RunOutcome {
  const limitMs = state.timeoutAt === undefined ? 0 : state.timeoutAt - state.startedAt;
  return { messages: [], exitCode: 124, stopReason: "error", errorMessage: `Subagent timed out after ${Math.round(limitMs / 1000)}s`, stderr: "" };
}

/**
 * A child chat's first run, watched again from its journal: the result as `subagent-host.ts`
 * makes it of the terminal event. `undefined`: the stream ended without one (watched again next
 * time).
 */
export async function watchChild(client: EngineClient, childChatId: string, signal?: AbortSignal): Promise<RunOutcome | undefined> {
  for (let attempt = 0; attempt < 3 && !signal?.aborted; attempt++) {
    let streamed = "";
    let lastError: string | undefined;
    let model: string | undefined;
    try {
      for await (const event of client.subscribe("WatchAgentEvents", { chatId: childChatId }, { signal })) {
        if (event?.type === "sessionStarted" && typeof event.model === "string" && event.model) model = event.model;
        else if (event?.type === "textDelta" && typeof event.text === "string") streamed += event.text;
        else if (event?.type === "error" && typeof event.message === "string") lastError = event.message;
        else if (event?.type === "done") {
          const answer = typeof event.result === "string" && event.result ? event.result : streamed;
          const messages = answer ? [{ role: "assistant", content: [{ type: "text", text: answer }] }] : [];
          const status = String(event.status ?? "completed");
          if (status === "errored") return { messages, exitCode: 0, stopReason: "error", errorMessage: (typeof event.error === "string" && event.error) || lastError || "subagent reported an error", stderr: "", model };
          if (status === "interrupted") return { messages, exitCode: 130, stopReason: "aborted", errorMessage: "Subagent was aborted from its Cypher session", stderr: "", model };
          return { messages, exitCode: 0, stopReason: "stop", stderr: "", model };
        }
      }
    } catch {
      if (signal?.aborted) return undefined;
    }
    await new Promise((resolve) => setTimeout(resolve, 500).unref?.());
  }
  return undefined;
}

// ============================================================================
// The tool
// ============================================================================

export const SUBAGENT_PARAMETERS = {
  type: "object",
  required: ["agent", "task"],
  properties: {
    agent: { type: "string", maxLength: TASK_STATE_LIMITS.agent, description: "Subagent name" },
    task: { type: "string", maxLength: TASK_STATE_LIMITS.task, description: "Task description for the subagent" },
    cwd: { type: "string", maxLength: TASK_STATE_LIMITS.cwd, description: "Working directory for the subagent" },
    as: { type: "string", maxLength: TASK_STATE_LIMITS.address, description: "Optional unique runtime address for this run (for example actor-a); identity still comes from agent" },
    readonly: { type: "boolean", description: "true: this run may not write project files (its bash runs in a read-only sandbox; temp dirs stay writable). A read-only profile is always read-only." },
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
};

const DESCRIPTION = [
  "Delegate a task to a subagent (isolated context, separate process).",
  "agent: logical subagent identity (defined in the agents directory, e.g. planner/reviewer/actor); task: task description; cwd: optional; as: optional unique runtime address for this process;",
  "async=true: run in background, return a runId immediately, inject the result into the conversation when done (non-blocking);",
  "async=false (default): wait synchronously for the result.",
  `timeoutSeconds: optional; omit unless the user explicitly requested a time. Default ${DEFAULT_SUBAGENT_TIMEOUT_SECONDS}s (6 hours), range ${MIN_SUBAGENT_TIMEOUT_SECONDS}-${MAX_SUBAGENT_TIMEOUT_SECONDS};`,
  "model / thinking: optional, for this run only; they replace the agent's configured model (provider/model) and thinking level. Omit to keep the agent's own;",
];
const MESSAGING_SENTENCE = "While running, a subagent may send_message (to=main) to reach you, or contact other subagents — reply promptly with reply_message. Synchronous tasks must use wait=false when contacting main.";

/** pi-agent-squad's description; its last sentence only where the parent has the messaging channel. */
export const SUBAGENT_DESCRIPTION = DESCRIPTION.join(" ");
export const SUBAGENT_DESCRIPTION_WITH_MESSAGING = [...DESCRIPTION, MESSAGING_SENTENCE].join(" ");

/**
 * A runtime whose tool calls cannot wait long (Antigravity cuts every MCP call at 3 minutes, its own
 * limit) runs subagents in the background unless the call says `async: false` (`backgroundByDefault`).
 */
const BACKGROUND_DEFAULT_LINES: readonly [string, string] = [
  "async: default true here: the subagent runs in the background, this call returns its runId at once, and its result is delivered to this conversation as a message when it finishes (non-blocking);",
  "async=false: wait for the result, only for a task sure to finish within 3 minutes — this runtime cuts a tool call there, and an abandoned synchronous subagent is cancelled.",
];
const backgroundDescription = (lines: readonly string[]): string[] => lines.map((line) => (line.startsWith("async=true") ? BACKGROUND_DEFAULT_LINES[0] : line.startsWith("async=false") ? BACKGROUND_DEFAULT_LINES[1] : line));
export const SUBAGENT_DESCRIPTION_BACKGROUND = backgroundDescription(DESCRIPTION).join(" ");
export const SUBAGENT_DESCRIPTION_BACKGROUND_WITH_MESSAGING = [...backgroundDescription(DESCRIPTION), MESSAGING_SENTENCE].join(" ");
export const SUBAGENT_PARAMETERS_BACKGROUND = {
  ...SUBAGENT_PARAMETERS,
  properties: { ...SUBAGENT_PARAMETERS.properties, async: { type: "boolean", description: "false=wait for the result (at most 3 minutes on this runtime); default true: run in the background and deliver the result later" } },
};

/** A child's message to the parent, as pi-agent-squad injected it. */
export interface IncomingMessage {
  customType: typeof INCOMING_MESSAGE_TYPE;
  content: string;
  display: true;
  details: { id: string; from: string; expectsReply: boolean; content: string; createdAt: number };
}

/** The chat's durable entries: a Pi session's branch, the Claude chat's sidecar. */
export interface TaskStore {
  entries(): readonly unknown[];
  append(type: string, data: unknown): void;
  /** Whether the message with this delivery id is already in the chat (Pi: its custom message entry). Absent: handing over is taken as done. */
  delivered?(deliveryId: string): boolean;
}

export interface SubagentDeps {
  /** Where profiles live, in order (a later one wins): the Runtime's `agents/`, then `<agentDir>/agents`. */
  agentDirs(): string[];
  /** The parent's model as a Pi id (`provider/id`), when the call's context names none. */
  parentModel?(): string | undefined;
  /** The chat's working directory, when the call's context names none. */
  cwd?(): string | undefined;
  /** What one call knows of the parent (the adapter's `chat`): Pi passes its `ExtensionContext`'s cwd, model and models. */
  context?(chat: unknown): SubagentContext;
  /**
   * A finished background run's message to the parent chat (a steer, or a new turn when idle):
   * `text` is what the model reads, `message` pi-agent-squad's whole message. `false`: it could
   * not be handed over (the driver is closing), so it stays owed.
   */
  deliver(text: string, message: BackgroundMessage): boolean | void;
  /**
   * A call with no `async` runs in the background (Antigravity: agy cuts every MCP call at 3 minutes).
   * Absent: it waits for the result (Pi, Claude).
   */
  backgroundByDefault?: boolean;
  /** A running child's message to the parent (the messaging channel). Absent: this parent has no channel. */
  inject?(message: IncomingMessage): void;
  /** The chat's durable entries, where background runs are recorded so that their results outlive the process (the outbox). */
  store?: TaskStore;
  /** Where the inspector's board goes (the adapter may attach one later, at its session start). */
  status?: StatusSink;
  env?: NodeJS.ProcessEnv;
  connect?: () => Promise<EngineClient>;
  /** The messaging-channel root StartSubagent records (fixed, for tests; else one per process and session). */
  messageRoot?: string;
  mint?: () => string;
  /**
   * Notified on transitions between idle (`false`) and active/pending background work (`true`):
   * running async subagents, recovered watched runs, undelivered background outbox results
   * (`resultInjected === false`), or pending child→main reply edges.
   */
  onBackgroundActivity?(active: boolean): void;
}

/** The feature one parent chat runs: the tool, and what its adapter wires to its runtime's events and commands. */
export interface Subagents {
  /** The `subagent` tool's descriptor (for `registerPiTools` / the SDK adapter). */
  tool: CypherTool<SubagentArgs, unknown>;
  /**
   * The outbox at a process's start: every background result the chat is still owed is
   * delivered, and every run still recorded as running is watched again; each at most once per
   * process. Resolves once everything owed has been handed over (tests; adapters do not wait).
   */
  recover(): Promise<void>;
  /** A session starts (Pi's `session_start`): the board's sink, the channel's root and router. */
  start(session: { id?: string; status?: StatusSink }): void;
  /** The session ends: the board is cleared, sync runs stop, the router ends. Recorded background runs stay owed or running. */
  shutdown(): void;
  /** The parent's `send_message` and `reply_message` (only where `inject` is given). */
  messagingTools(): CypherTool[];
  /** `/subagent-status`'s text. */
  statusText(): string;
  /** `/subagent-retry <runId>`: what to tell the owner. */
  retry(runId: string, chat?: unknown): CommandReply;
  /**
   * One of the `answered` commands (`SUBAGENT_COMMANDS`), as a runtime receives it: its name, its
   * arguments (the text after the name), the call context (`chat`, as the tool's) and the entries
   * `/orchestrate` reads (default: the store's); `/orchestrate on|off` records its entry through
   * the store. `undefined`: not one of them.
   */
  command(name: string, args: unknown, chat?: unknown, entries?: readonly unknown[]): CommandReply | undefined;
  /** Run ids `/subagent-retry` can take, newest first. */
  retryable(): { runId: string; address: string; status: PersistedTaskStatus }[];
  /** The inspector's board. */
  board: CypherStatusPublisher;
  /** Whether any background run, pending outbox delivery, or pending child→main reply is active. */
  hasBackgroundActivity(): boolean;
}

const MESSAGE_ROOT_BASE = join(tmpdir(), `cypher-subagents-${typeof process.getuid === "function" ? process.getuid() : "user"}-${randomUUID()}`);
const sessionRoot = (sessionId: string) => join(MESSAGE_ROOT_BASE, sessionId.replace(/[^\w.-]+/g, "_"));

const normalizeCwd = (value: string): string => {
  const resolved = resolve(value);
  try {
    return realpathSync(resolved);
  } catch {
    return resolved;
  }
};

/** How long a handed-over result is looked for in the chat before it is handed over again (`delivered`). */
const DELIVERY_POLL_MS = 250;

export function subagents(deps: SubagentDeps): Subagents {
  const mint = deps.mint ?? (() => randomUUID());
  const env = deps.env ?? sessionEnv();
  const connect = deps.connect ?? (() => connectFromEnv(env));
  /** This process: a run another process owned and left running is not being watched. */
  const ownerRuntimeId = randomUUID();
  const recovering = new Set<string>();
  const known = new Map<string, PersistedTaskState>();
  const live = new Map<string, { runId: string; address: string; agent: string; task: string; startedAt: number; updatedAt: number }>();
  const controllers = new Map<string, AbortController>();
  /** The runs in `controllers` started with `async: true`. */
  const backgroundRuns = new Set<string>();
  const activeRuns = new ActiveRunRegistry();
  const waitGraph = new MessageWaitGraph();
  const board = new CypherStatusPublisher();
  if (deps.status) board.attach(deps.status);
  const pendingMainReplyEdges = new Map<string, { release: () => void; timer?: ReturnType<typeof setTimeout> }>();
  let generation = 0;
  let accepting = true;
  let root: string | undefined = deps.messageRoot;
  let router: MessageRouter | undefined;
  let routerState: MessageRouterState | undefined;
  let bgActive = false;

  const computeBackgroundActivity = (): boolean => {
    if (!accepting) return false;
    if (live.size > 0 || backgroundRuns.size > 0 || pendingMainReplyEdges.size > 0) return true;
    for (const state of known.values()) {
      if (state.mode === "async" && isTerminalTaskStatus(state.status) && state.resultInjected === false && Boolean(state.deliveryId)) {
        return true;
      }
    }
    return false;
  };
  const syncBackgroundActivity = (): void => {
    const next = computeBackgroundActivity();
    if (next === bgActive) return;
    bgActive = next;
    deps.onBackgroundActivity?.(next);
  };

  const messageRoot = () => {
    if (!root) {
      root = sessionRoot("ephemeral");
      ensureChannelRoot(MESSAGE_ROOT_BASE);
      ensureChannelRoot(root);
    }
    return root;
  };
  const contextOf = (chat: unknown): SubagentContext => {
    const context = deps.context?.(chat) ?? {};
    return { cwd: context.cwd ?? deps.cwd?.(), parentModel: context.parentModel ?? deps.parentModel?.(), models: context.models };
  };
  const states = (): Map<string, PersistedTaskState> => {
    const all = deps.store ? reconstructTaskStates(deps.store.entries()) : new Map<string, PersistedTaskState>();
    for (const [runId, state] of known) if (!all.has(runId) || all.get(runId)!.updatedAt < state.updatedAt) all.set(runId, state);
    return all;
  };
  const record = (state: PersistedTaskState): PersistedTaskState => {
    known.set(state.runId, state);
    try {
      deps.store?.append(TASK_STATE_ENTRY, state);
    } catch (error) {
      process.stderr.write(`subagent: the background run ${state.runId.slice(0, 8)} could not be recorded: ${errorText(error)}\n`);
    }
    syncBackgroundActivity();
    return state;
  };
  const transition = (state: PersistedTaskState, patch: Partial<PersistedTaskState>): PersistedTaskState => record({ ...state, ...patch, version: TASK_STATE_VERSION, runId: state.runId, updatedAt: Math.max(Date.now(), state.updatedAt) });

  /** Hand an owed message over; recorded as injected once the chat has it. */
  const handOver = (state: PersistedTaskState): void => {
    const deliveryId = state.deliveryId!;
    if (deps.store?.delivered?.(deliveryId)) {
      transition(state, { resultInjected: true });
      return;
    }
    const message = backgroundMessage(state);
    if (deps.deliver(message.text, message) === false) return;
    if (!deps.store?.delivered) {
      transition(state, { resultInjected: true });
      return;
    }
    // Pi: the chat holds the message once Pi has taken it; until then it stays owed (a crash before re-delivers it).
    const token = generation;
    const confirm = (tries: number) => {
      if (token !== generation) return;
      if (deps.store!.delivered!(deliveryId)) {
        transition(state, { resultInjected: true });
        return;
      }
      if (tries > 0) setTimeout(() => confirm(tries - 1), DELIVERY_POLL_MS).unref?.();
    };
    confirm(4 * 60 * 30);
  };

  /** A finished run's record and hand-over (pi-agent-squad's background completion). */
  const settle = (state: PersistedTaskState, outcome: RunOutcome | { error: unknown; aborted: boolean }): void => {
    const now = Date.now();
    let next: PersistedTaskState;
    if ("error" in outcome) {
      const message = errorText(outcome.error);
      board.settleIfLive(state.runId, "error", message);
      const cancelled = outcome.aborted || /\b(?:timed out|cancelled|canceled|aborted)\b/i.test(message);
      next = transition(state, { status: cancelled ? "cancelled" : "failed", error: boundTaskText(message, TASK_STATE_LIMITS.error), deliveryId: resultDeliveryId(state.runId), resultInjected: false, endedAt: now });
    } else {
      const output = finalOutput(outcome.messages) || "(no text output)";
      const failureReason =
        outcome.exitCode !== 0 ? outcome.errorMessage || outcome.stderr || `process exited with code ${outcome.exitCode}` : outcome.stopReason === "error" ? outcome.errorMessage || "subagent reported an error" : "";
      const cancelled = outcome.exitCode === 124 || outcome.stopReason === "aborted" || /\b(?:timed out|cancelled|canceled|aborted)\b/i.test(outcome.errorMessage ?? "");
      const status: PersistedTaskStatus = outcome.exitCode === 0 && outcome.stopReason !== "error" && outcome.stopReason !== "aborted" ? "completed" : cancelled ? "cancelled" : "failed";
      if (outcome.model) board.update(state.runId, { model: outcome.model });
      board.settleIfLive(state.runId, status === "completed" ? "done" : "error", status === "completed" ? undefined : failureReason || status);
      next =
        status === "completed"
          ? transition(state, { status, resultSummary: boundTaskText(output, TASK_STATE_LIMITS.resultSummary), deliveryId: resultDeliveryId(state.runId), resultInjected: false, endedAt: now })
          : transition(state, {
              status,
              error: boundTaskText(failureReason || outcome.errorMessage || `Subagent ${status}.`, TASK_STATE_LIMITS.error),
              ...(output === "(no text output)" ? {} : { resultSummary: boundTaskText(output, TASK_STATE_LIMITS.resultSummary) }),
              deliveryId: resultDeliveryId(state.runId),
              resultInjected: false,
              endedAt: now,
            });
    }
    handOver(next);
  };

  const resolveAddress = (agents: readonly AgentProfile[], agent: AgentProfile, runId: string, requested?: string): string => {
    const address = requested?.trim() || `${agent.name}#${runId.slice(0, 8)}`;
    validateLaunchText("address", address);
    if (
      (requested && (!/^[A-Za-z0-9_.-]+$/.test(address) || address === "." || address === ".." || agents.some((candidate) => candidate.name === address) || address === MAIN_AGENT)) ||
      address === MAIN_AGENT ||
      activeRuns.hasAddress(address)
    ) {
      throw new Error(`Invalid or unavailable runtime address "${address}". Use a unique name matching [A-Za-z0-9_.-] that is not a logical agent name or "main".`);
    }
    return address;
  };

  const routedTimeout = (msg: MessageRequest): number =>
    Math.min(MAX_SUBAGENT_TIMEOUT_SECONDS * 1000, Math.max(MIN_SUBAGENT_TIMEOUT_SECONDS * 1000, msg.timeoutMs ?? DEFAULT_SUBAGENT_TIMEOUT_SECONDS * 1000));
  const routedPrompt = (msg: MessageRequest): string =>
    [
      `You received a message from ${msg.from === MAIN_AGENT ? "the main agent" : `subagent ${msg.from}`} (message id ${msg.id}):`,
      "",
      msg.content,
      "",
      `Process this message and give your reply. Your reply will be sent back to ${msg.from === MAIN_AGENT ? "the main agent" : msg.from}.`,
    ].join("\n");

  /** A live run in the address registry (pi-agent-squad's `createDirectRun`): routed messages steer it. */
  const directRun = (agent: AgentProfile, runId: string, mode: "background" | "task", address: string, readOnly: boolean, runCwd: string) => {
    if (activeRuns.hasAddress(address)) throw new Error(`Runtime address "${address}" became unavailable before launch.`);
    let resolveSession!: (session: RoutedSession) => void;
    let rejectSession!: (error: Error) => void;
    const session = new Promise<RoutedSession>((ok, fail) => {
      resolveSession = ok;
      rejectSession = fail;
    });
    void session.catch(() => {});
    let routeTail = Promise.resolve();
    const run: ActiveRun = {
      runId,
      agent: agent.name,
      address,
      mode,
      readOnly,
      cwd: normalizeCwd(runCwd),
      startedAt: Date.now(),
      session,
      route: async (msg, signal) => {
        let release!: () => void;
        const current = new Promise<void>((ok) => (release = ok));
        const previous = routeTail;
        routeTail = previous.catch(() => {}).then(() => current);
        await previous.catch(() => {});
        try {
          const handle = await session;
          if (!handle.sendAndWait) throw new Error("The active run does not support routed messages.");
          const reply = await handle.sendAndWait(routedPrompt(msg), routedTimeout(msg), signal);
          return reply || `(subagent ${address} gave no reply)`;
        } finally {
          release();
        }
      },
    };
    activeRuns.register(run);
    return { address, resolveSession, rejectSession };
  };

  const spawn = (agent: AgentProfile, task: string, address: string, cwd: string | undefined, runId: string, mode: "sync" | "async", toolCallId: string | undefined, signal: AbortSignal | undefined, timeoutMs: number, hooks: { onChildChat?: (id: string) => void; onSession?: (session: RoutedSession) => void }) =>
    spawnCypherHostedSubagent(
      {
        agent,
        task,
        address,
        cwd,
        messageRoot: messageRoot(),
        runId,
        childIndex: 0,
        signal,
        timeoutMs,
        onEvent: (event) => board.observeChildEvent(runId, event),
        onSession: hooks.onSession,
      },
      {
        mode,
        ...(toolCallId ? { toolCallId } : {}),
        onChildChat: (childChatId) => {
          board.linkChild(runId, childChatId);
          hooks.onChildChat?.(childChatId);
        },
      },
      { env, ...(deps.connect ? { connect: deps.connect } : {}) },
    );

  /** pi-agent-squad's `launchBackground`. */
  function launchBackground(profile: AgentProfile, taskText: string, context: SubagentContext, cwdOverride: string | undefined, timeoutMs: number, requestedAddress: string | undefined, readOnly: boolean, retryOf?: string, toolCallId?: string): { runId: string; address: string } {
    // A retried read-only run stays read-only, whatever its profile says now.
    const agent = withAccess(profile, readOnly);
    if (!accepting) throw new Error("This Pi session is shutting down and cannot accept new subagent tasks.");
    validateLaunchText("agent", agent.name);
    validateLaunchText("task", taskText, { allowEmpty: true });
    const runCwd = normalizeCwd(cwdOverride ?? context.cwd ?? currentSessionContext()?.cwd ?? process.cwd());
    validateLaunchText("cwd", runCwd);
    const runId = mint();
    const address = resolveAddress(discoverAgents(deps.agentDirs()), agent, runId, requestedAddress);
    const startedAt = Date.now();
    const effectiveTimeoutMs = Math.max(1000, timeoutMs);
    let state = record({
      version: TASK_STATE_VERSION,
      runId,
      address,
      agent: agent.name,
      task: taskText,
      cwd: runCwd,
      readOnly,
      mode: "async",
      status: "starting",
      startedAt,
      updatedAt: startedAt,
      timeoutAt: Math.min(Number.MAX_SAFE_INTEGER, startedAt + effectiveTimeoutMs),
      ...(retryOf ? { retryOf } : {}),
      ownerRuntimeId,
    });
    let direct: ReturnType<typeof directRun>;
    try {
      direct = directRun(agent, runId, "background", address, readOnly, runCwd);
    } catch (error) {
      transition(state, { status: "failed", error: boundTaskText(errorText(error), TASK_STATE_LIMITS.error), endedAt: Date.now() });
      throw error;
    }
    const controller = new AbortController();
    controllers.set(runId, controller);
    backgroundRuns.add(runId);
    live.set(runId, { runId, address, agent: agent.name, task: taskText, startedAt, updatedAt: startedAt });
    syncBackgroundActivity();
    // The call returns a launch ack at once, so the board is the only thing that keeps the inspector's row alive.
    board.start({ runId, toolCallId, agent: agent.name, task: taskText, mode: "async", model: agent.model, startedAt });
    const token = generation;
    void spawn(agent, taskText, address, cwdOverride, runId, "async", toolCallId, controller.signal, effectiveTimeoutMs, {
      onChildChat: (childChatId) => {
        state = transition(state, { status: "running", childChatId });
        const view = live.get(runId);
        if (view) view.updatedAt = state.updatedAt;
      },
      onSession: (session) => direct.resolveSession(session),
    })
      .then((result) => {
        activeRuns.remove(runId);
        if (token === generation) settle(state, result);
      })
      .catch((error) => {
        activeRuns.remove(runId);
        direct.rejectSession(error instanceof Error ? error : new Error(String(error)));
        if (token === generation && !isTerminalTaskStatus(state.status)) settle(state, { error, aborted: controller.signal.aborted });
      })
      .finally(() => {
        controllers.delete(runId);
        backgroundRuns.delete(runId);
        live.delete(runId);
        activeRuns.remove(runId);
        // An early return above (a stale session) must never leave a runner on the board.
        board.settleIfLive(runId, "done");
        syncBackgroundActivity();
      });
    return { runId, address };
  }

  async function recover(): Promise<void> {
    if (!deps.store) return;
    const work: Promise<void>[] = [];
    for (const state of reconstructTaskStates(deps.store.entries()).values()) {
      if (state.mode !== "async" || recovering.has(state.runId)) continue;
      // This process's own runs are still watched by it.
      if (state.ownerRuntimeId === ownerRuntimeId) continue;
      if (isTerminalTaskStatus(state.status)) {
        if (state.resultInjected === false && state.deliveryId) {
          recovering.add(state.runId);
          known.set(state.runId, state);
          syncBackgroundActivity();
          handOver(state);
        }
        continue;
      }
      recovering.add(state.runId);
      if (!state.childChatId) {
        // The parent ended before the engine made the child: nothing ran, nothing to watch.
        transition(state, { status: "interrupted", error: "Owning runtime ended before the subagent's chat was created.", endedAt: Date.now() });
        continue;
      }
      const owned = transition(state, { ownerRuntimeId });
      const token = generation;
      board.start({ runId: state.runId, agent: state.agent, task: state.task, mode: "async", startedAt: state.startedAt });
      board.linkChild(state.runId, state.childChatId);
      live.set(state.runId, { runId: state.runId, address: state.address, agent: state.agent, task: state.task, startedAt: state.startedAt, updatedAt: owned.updatedAt });
      syncBackgroundActivity();
      // The run's time limit outlives the process that started it: watched
      // again, the child is stopped at the recorded `timeoutAt`, as the first
      // process would have stopped it (subagent-host.ts's timeout).
      const timeout = new AbortController();
      const timer =
        state.timeoutAt === undefined ? undefined : setTimeout(() => timeout.abort(), Math.max(0, state.timeoutAt - Date.now()));
      timer?.unref?.();
      work.push(
        (async () => {
          let client: EngineClient | undefined;
          try {
            client = await connect();
            const result = await watchChild(client, state.childChatId!, timeout.signal);
            if (!result && timeout.signal.aborted) {
              await client
                .call("QueueCommand", { chatId: state.childChatId, command: { kind: "interrupt" } }, { timeoutMs: RECOVERED_INTERRUPT_TIMEOUT_MS })
                .catch(() => {});
              if (token === generation) settle(owned, recoveredTimeout(state));
              return;
            }
            // Not seen to finish: left as it is, watched again by the next process.
            if (result && token === generation) settle(owned, result);
          } catch (error) {
            process.stderr.write(`subagent: background run ${state.runId.slice(0, 8)} could not be watched again: ${errorText(error)}\n`);
          } finally {
            if (timer) clearTimeout(timer);
            client?.close();
            live.delete(state.runId);
            board.settleIfLive(state.runId, "done");
            syncBackgroundActivity();
          }
        })(),
      );
    }
    await Promise.all(work);
  }

  // ---- the messaging router (pi-agent-squad's, less its resident pool) ----
  const releaseMainReplyEdge = (messageId: string) => {
    const pending = pendingMainReplyEdges.get(messageId);
    if (!pending) return;
    pendingMainReplyEdges.delete(messageId);
    if (pending.timer) clearTimeout(pending.timer);
    pending.release();
    syncBackgroundActivity();
  };
  const trackMainReplyEdge = (msg: MessageRequest, release: () => void) => {
    releaseMainReplyEdge(msg.id);
    const deadline = msg.expiresAt ?? Date.now() + (msg.timeoutMs ?? DEFAULT_SUBAGENT_TIMEOUT_SECONDS * 1000);
    const timer = setTimeout(() => releaseMainReplyEdge(msg.id), Math.max(1000, deadline - Date.now() + 1000));
    timer.unref?.();
    pendingMainReplyEdges.set(msg.id, { release, timer });
    syncBackgroundActivity();
  };
  const writeReplyTo = (msg: MessageRequest, content: string, at: string): boolean => {
    try {
      writeReply(channelDir(at, msg.fromRunId, msg.fromAgent, msg.fromChildIndex), msg.id, content);
      removeRequestFile(msg);
      releaseMainReplyEdge(msg.id);
      return true;
    } catch {
      return false;
    }
  };
  const completeRoutedMessage = (msg: MessageRequest, content: string, at: string) => {
    if (msg.from === MAIN_AGENT) return;
    if (msg.expectsReply) {
      if (!writeReplyTo(msg, content, at)) throw new Error(`Failed to write reply for message ${msg.id}.`);
      return;
    }
    removeRequestFile(msg);
  };
  const startRouter = (at: string) => {
    if (!deps.inject) return;
    const inject = deps.inject;
    routerState = {
      root: at,
      matchesContext: () => true,
      // to main: into the parent's chat; the model replies with reply_message
      onMainMessage: (msg) => {
        if (msg.expectsReply) {
          const acquired = waitGraph.acquire(msg.from, MAIN_AGENT);
          if (acquired.cycle) {
            if (!writeReplyTo(msg, deadlockMessage(acquired.cycle), at)) throw new Error("Failed to write deadlock-prevention reply.");
            return;
          }
          if (acquired.release) trackMainReplyEdge(msg, acquired.release);
        }
        try {
          const protocolInstruction = msg.expectsReply ? `Reply with the reply_message tool, using message_id=${msg.id}.` : "This is a fire-and-forget message; no reply is required.";
          inject({
            customType: INCOMING_MESSAGE_TYPE,
            content: [`[message from ${msg.from}] message_id=${msg.id}`, msg.content, protocolInstruction].join("\n\n"),
            display: true,
            details: { id: msg.id, from: msg.from, expectsReply: msg.expectsReply, content: msg.content, createdAt: msg.createdAt },
          });
          if (!msg.expectsReply) removeRequestFile(msg);
        } catch (error) {
          if (msg.expectsReply) {
            releaseMainReplyEdge(msg.id);
            writeReplyTo(msg, `Failed to deliver message to main: ${errorText(error)}`, at);
          }
          throw error;
        }
      },
      // to a subagent: its live run (a steer into its child chat), its reply written back
      onChildMessage: async (msg, signal) => {
        const agents = discoverAgents(deps.agentDirs());
        const targetRun = activeRuns.resolve(msg.to);
        const fail = (reply: string) => {
          completeRoutedMessage(msg, reply, at);
          if (msg.from === MAIN_AGENT) throw new Error(reply);
          return reply;
        };
        if (!targetRun && !agents.some((a) => a.name === msg.to)) return fail(`Unknown subagent "${msg.to}"`);
        // Every subagent is a child chat that runs only while its run does (no resident processes).
        if (!targetRun) return fail(`Subagent "${msg.to}" has no active process.`);
        const sender = activeRuns.findSender(msg);
        if (sender?.runId === targetRun.runId) return fail(`Cannot send a message to the same active run (${targetRun.address}).`);
        let releaseWait: (() => void) | undefined;
        if (msg.expectsReply) {
          const acquired = waitGraph.acquire(msg.from, targetRun.address);
          if (acquired.cycle) return fail(deadlockMessage(acquired.cycle));
          releaseWait = acquired.release;
        }
        const activityId = `message:${msg.id}`;
        // Subagent-to-subagent traffic has no parent tool call; the inspector shows it as its own `message` row.
        board.start({ runId: activityId, agent: targetRun.address, task: msg.content, mode: "message" });
        try {
          const replyText = await targetRun.route(msg, signal);
          completeRoutedMessage(msg, replyText, at);
          return replyText;
        } catch (error) {
          const reply = `Target subagent ${targetRun.address} failed to process the message: ${errorText(error)}`;
          board.settleIfLive(activityId, "error", errorText(error));
          completeRoutedMessage(msg, reply, at);
          if (msg.from === MAIN_AGENT) throw new Error(reply);
          return reply;
        } finally {
          releaseWait?.();
          board.settleIfLive(activityId, "done");
        }
      },
      onMessageReplied: (msg) => releaseMainReplyEdge(msg.id),
      onMessageExpired: (msg) => releaseMainReplyEdge(msg.id),
    };
    router = createMessageRouter(routerState);
    router.start();
  };

  const tool: CypherTool<SubagentArgs, unknown> = {
    name: "subagent",
    label: "Subagent",
    description: deps.backgroundByDefault
      ? deps.inject
        ? SUBAGENT_DESCRIPTION_BACKGROUND_WITH_MESSAGING
        : SUBAGENT_DESCRIPTION_BACKGROUND
      : deps.inject
        ? SUBAGENT_DESCRIPTION_WITH_MESSAGING
        : SUBAGENT_DESCRIPTION,
    parameters: deps.backgroundByDefault ? SUBAGENT_PARAMETERS_BACKGROUND : SUBAGENT_PARAMETERS,
    readOnly: true,
    async handler(args, call) {
      return await run(args, call);
    },
  };

  const api: Subagents = {
    tool,
    board,
    recover,
    hasBackgroundActivity: () => computeBackgroundActivity(),

    start(session) {
      generation++;
      accepting = true;
      if (session.status) board.attach(session.status);
      if (deps.messageRoot === undefined) {
        root = sessionRoot(session.id || "ephemeral");
        ensureChannelRoot(MESSAGE_ROOT_BASE);
        sweepMessageRoots(MESSAGE_ROOT_BASE);
        ensureChannelRoot(root);
      }
      router?.dispose();
      startRouter(messageRoot());
      syncBackgroundActivity();
    },

    shutdown() {
      accepting = false;
      generation++;
      // A sync run's call dies with this process, so its child is stopped; a background run's
      // child lives on and the next process of the chat watches it again (`recover`).
      for (const [runId, controller] of controllers) controller.abort(backgroundRuns.has(runId) ? SUBAGENT_DETACHED : undefined);
      controllers.clear();
      backgroundRuns.clear();
      for (const pending of pendingMainReplyEdges.values()) {
        if (pending.timer) clearTimeout(pending.timer);
        pending.release();
      }
      pendingMainReplyEdges.clear();
      waitGraph.clear();
      router?.dispose();
      router = undefined;
      routerState = undefined;
      activeRuns.clear();
      live.clear();
      recovering.clear();
      board.shutdown();
      sweepMessageRoots(MESSAGE_ROOT_BASE);
      syncBackgroundActivity();
    },

    messagingTools: () => (deps.inject ? mainMessagingTools(() => routerState) : []),

    statusText() {
      const persisted = states();
      const views = [...live.values()].map((task) => {
        const state = persisted.get(task.runId);
        return { ...task, status: state?.status === "starting" || state?.status === "running" ? state.status : ("running" as const), updatedAt: state?.updatedAt ?? task.updatedAt };
      });
      const taskRunIds = new Set(views.map((task) => task.runId));
      const others = activeRuns.list().filter((run) => !taskRunIds.has(run.runId));
      const activeLines = others.slice(0, 10).map((run) => `- ${run.address} -> ${run.agent} [${run.mode}] (run ${run.runId.slice(0, 8)})`);
      return [formatTaskStatus(views, persisted), activeLines.length ? `Other live processes:\n${activeLines.join("\n")}${others.length > 10 ? "\n- … more live processes omitted" : ""}` : ""].join("\n");
    },

    retryable() {
      return [...states().values()]
        .filter((state) => isRetryableTaskStatus(state.status))
        .sort((a, b) => b.updatedAt - a.updatedAt)
        .map((state) => ({ runId: state.runId, address: state.address, status: state.status }));
    },

    command(name, args, chat, entries) {
      switch (name) {
        case "orchestrate": {
          const { text, entry } = orchestrateCommand(args, entries ?? deps.store?.entries() ?? []);
          if (entry) {
            try {
              deps.store?.append(ORCHESTRATOR_MODE_ENTRY, entry);
            } catch {
              /* ignore (pi-agent-squad's) */
            }
          }
          return { text, level: "info" };
        }
        case "subagents":
          return { text: agentsText(discoverAgents(deps.agentDirs())), level: "info" };
        case "subagent-status":
          return { text: api.statusText(), level: "info" };
        case "subagent-retry": {
          const raw = Array.isArray(args) ? String(args[0] ?? "") : String(args ?? "");
          return api.retry(raw.trim().split(/\s+/)[0] ?? "", chat);
        }
        default:
          return undefined;
      }
    },

    retry(oldRunId, chat) {
      if (!oldRunId) return { text: "Usage: /subagent-retry <runId>", level: "warning" };
      const previous = states().get(oldRunId);
      if (!previous) return { text: `No task "${oldRunId}" exists on the current branch.`, level: "error" };
      if (!isRetryableTaskStatus(previous.status)) {
        return { text: `Task ${oldRunId.slice(0, 8)} is ${previous.status} and cannot be retried. Only interrupted, failed, or cancelled tasks are retryable.`, level: "warning" };
      }
      const agent = discoverAgents(deps.agentDirs()).find((candidate) => candidate.name === previous.agent);
      if (!agent) return { text: `Cannot retry run ${oldRunId.slice(0, 8)} because subagent "${previous.agent}" no longer exists.`, level: "error" };
      const originalTimeoutMs =
        previous.timeoutAt !== undefined
          ? Math.max(MIN_SUBAGENT_TIMEOUT_SECONDS * 1000, Math.min(MAX_SUBAGENT_TIMEOUT_SECONDS * 1000, previous.timeoutAt - previous.startedAt))
          : DEFAULT_SUBAGENT_TIMEOUT_SECONDS * 1000;
      try {
        const launched = launchBackground(agent, previous.task, contextOf(chat), previous.cwd, originalTimeoutMs, undefined, previous.readOnly, previous.runId);
        return { text: `Retry started at ${launched.address} (new run ${launched.runId.slice(0, 8)}, retry of ${previous.runId.slice(0, 8)}).`, level: "info" };
      } catch (error) {
        return { text: `Failed to retry run ${oldRunId.slice(0, 8)}: ${errorText(error)}`, level: "error" };
      }
    },
  };
  return api;

  async function run(args: SubagentArgs, { signal, toolUseId, progress, chat }: ToolCall<unknown>): Promise<ToolResult> {
    if (!accepting) return failed("This Pi session is shutting down and cannot accept new subagent tasks.");
    const context = contextOf(chat);
    const agents = discoverAgents(deps.agentDirs());
    const defined = agents.find((agent) => agent.name === args.agent);
    if (!defined) return failed(`Unknown subagent "${args.agent}". Available: ${agents.map((agent) => agent.name).join(", ") || "none"}`);
    const launch = resolveLaunchAgent(defined, args, context);
    if ("error" in launch) return failed(launch.error);
    // Read-only is the profile's (`readonly: true`) or the call's; a call only tightens it (owner, 12 Dec 2026):
    // the child's bash then runs in a read-only sandbox on every runtime (StartSubagent `readOnly`).
    const readOnly = args.readonly === true || launch.agent.readOnly === true;
    const agent = withAccess(launch.agent, readOnly);
    const timeoutSeconds = Math.min(MAX_SUBAGENT_TIMEOUT_SECONDS, Math.max(MIN_SUBAGENT_TIMEOUT_SECONDS, args.timeoutSeconds ?? DEFAULT_SUBAGENT_TIMEOUT_SECONDS));
    const timeoutMs = timeoutSeconds * 1000;

    if (args.async ?? deps.backgroundByDefault === true) {
      try {
        const { runId, address } = launchBackground(agent, args.task, context, args.cwd, timeoutMs, args.as, readOnly, undefined, toolUseId || undefined);
        return text(
          `Started background subagent ${args.agent} at address ${address} (run ${runId.slice(0, 8)}). Send messages to that address to reach this exact process; the logical name ${args.agent} resolves to the newest active run.`,
          { mode: "async", runId, address },
        );
      } catch (error) {
        return failed(`Failed to start background subagent: ${errorText(error)}`);
      }
    }

    progress?.(text(`Starting ${args.agent} subagent...`));
    const runId = mint();
    const runController = new AbortController();
    const forwardAbort = () => runController.abort();
    controllers.set(runId, runController);
    if (signal?.aborted) forwardAbort();
    else signal?.addEventListener("abort", forwardAbort, { once: true });
    let direct: ReturnType<typeof directRun>;
    try {
      validateLaunchText("task", args.task, { allowEmpty: true });
      direct = directRun(agent, runId, "task", resolveAddress(agents, agent, runId, args.as), readOnly, args.cwd ?? context.cwd ?? process.cwd());
    } catch (error) {
      signal?.removeEventListener("abort", forwardAbort);
      controllers.delete(runId);
      return failed(errorText(error));
    }
    const acquired = waitGraph.acquire(MAIN_AGENT, direct.address);
    if (acquired.cycle) {
      signal?.removeEventListener("abort", forwardAbort);
      controllers.delete(runId);
      activeRuns.remove(runId);
      return failed(deadlockMessage(acquired.cycle));
    }
    board.start({ runId, toolCallId: toolUseId || undefined, agent: agent.name, task: args.task, mode: "sync", model: agent.model });
    let result: HostedResult;
    try {
      result = await spawn(agent, args.task, direct.address, args.cwd, runId, "sync", toolUseId || undefined, runController.signal, timeoutMs, { onSession: (session) => direct.resolveSession(session) });
    } catch (error) {
      direct.rejectSession(error instanceof Error ? error : new Error(String(error)));
      board.settleIfLive(runId, "error", errorText(error));
      // Nothing was started (CypherHostUnavailable) or the run was lost/aborted: the call fails with the message.
      if (error instanceof CypherHostUnavailable) throw new Error(`Subagent ${args.agent} could not start: ${error.message}`);
      throw error;
    } finally {
      signal?.removeEventListener("abort", forwardAbort);
      controllers.delete(runId);
      activeRuns.remove(runId);
      acquired.release?.();
    }
    const output = finalOutput(result.messages);
    // Terminal truth for the inspector: the tool result settles the row too, but only the board carries the model, the reason and the end time.
    if (result.model) board.update(runId, { model: result.model });
    const failure =
      result.exitCode !== 0 ? `exit ${result.exitCode}: ${result.stderr || result.errorMessage || "unknown error"}` : result.stopReason === "error" ? result.errorMessage || "subagent reported an error" : "";
    board.settleIfLive(runId, failure ? "error" : "done", failure || undefined);
    if (result.exitCode !== 0) return failed(`Subagent ${args.agent} failed (exit ${result.exitCode}): ${result.stderr || result.errorMessage || "unknown error"}`, { result });
    if (result.stopReason === "error") return failed(`Subagent ${args.agent} errored: ${result.errorMessage || "unknown error"}`, { result });
    return text(output || `(subagent ${args.agent} produced no text output)`, { result });
  }
}
