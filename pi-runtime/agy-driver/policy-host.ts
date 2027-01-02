/**
 * The permission library's Antigravity host adapter (docs/design/antigravity.md §Q3, runtimes.md
 * §5.1/§5.2). It is the Claude adapter (claude-driver/claude-host.ts `ClaudePolicy`: the records
 * per call id, the hook's early answer when the owner is asked, the later permission request
 * waiting on that decision, no record = deny) with agy's vocabulary:
 *
 * - The plugin's PreToolUse hook (hook-bridge.mjs → the driver's socket) is `preToolUse`; its
 *   allow / deny / ask become agy's `auto_approve` / `deny` / `force_ask` (`hookAnswer`).
 * - ACP `session/request_permission` is `canUseTool` (the decision recorded for that toolCallId).
 * - Each agy tool is decided by ONE table (`AGY_POLICY_TOOLS`, the tool split of 2026-12-11,
 *   docs/development/agy-tool-split.md): agy's file tools as Pi's file tools (`authorize`), web
 *   tools as Pi's tool gate, MCP resources by their server, its bookkeeping (steps, focus, finish,
 *   question) allowed, its images as a write into the conversation's own artifact folder; every
 *   tool Cypher has its own of (run_command → bash, agy's subagents, schedule, its permission
 *   tools, …) is denied with a reason that names Cypher's tool, so the model moves over after one
 *   call. A tool the table does not know asks the owner every call (R4): Cypher cannot check what
 *   it cannot read. `pi-runtime/agy-driver/fixtures/agy-<version>-tools.json` lists what agy
 *   offers; agy-tools.test.mjs fails when one of those has no row.
 * - Cypher's own MCP tools (`mcp_cypher_<tool>`) are allowed here; their handlers decide at
 *   execution, as on Claude. Owner MCP tools (`mcp_<server>_<tool>`) go through Pi's tool gate
 *   under their Claude name (`mcp__<server>__<tool>`), so settings name them once for both.
 */
import { lstatSync, realpathSync } from "node:fs";
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { ClaudePolicy } from "../claude-driver/claude-host.ts";
import type { ClaudeHostInit } from "../claude-driver/claude-host.ts";
import type { ToolPermission } from "../claude-driver/mapper.ts";
import { decideCommand } from "../policy/decide.ts";
import type { Predecided } from "../policy/decide.ts";
import type { FloorHit } from "../policy/floor.ts";
import type { RequestHost } from "../policy/host.ts";
import { AGY_CYPHER_PREFIX, AGY_MCP_CALLS, agyInput, agyMcpParts, agyResolvedCall, cypherToolName, isCypherServer } from "./tool-kinds.ts";

type Decision = Awaited<ReturnType<ClaudePolicy["decide"]>>;
type Input = Record<string, unknown>;

/** How the policy decides one agy tool: as which Pi tool, from which args (first key present wins). */
export type AgyPolicyRow =
  | { as: "files"; pi: string; capability: "read" | "write"; path: string[]; defaultPath?: string }
  | { as: "image"; reads: string[] }
  | { as: "resource"; server: string[] }
  | { as: "mcp-call"; server: string[]; tool: string[]; args: string[] }
  | { as: "tool"; pi: string }
  | { as: "allow"; pi?: string }
  | { as: "deny"; reason: Pointer };

/** A deny row's reason: fixed, or worded from the Cypher tools this chat offers (bare names). */
export type Pointer = string | ((cypherTools: readonly string[]) => string);

/** A deny row's reason for this chat. */
export function pointerText(reason: Pointer, cypherTools: readonly string[]): string {
  return typeof reason === "function" ? reason(cypherTools) : reason;
}

/** Cypher's routine tool (a workspace chat's, docs/design: bots `save_routine`). */
const SAVE_ROUTINE = "save_routine";

/**
 * Pi's tools that reach owner MCP servers (Pi offers MCP only through them; the harness's
 * `reaches_mcp`): a run held to a list without one gets no owner MCP tool or resource.
 */
export const MCP_REACH = ["codemode", "tool_search"];

/** Cypher's tools as agy's model calls them (Cypher's MCP server, tool-kinds.ts). */
const BASH = `${AGY_CYPHER_PREFIX}bash`;
const WAIT = `${AGY_CYPHER_PREFIX}wait`;
const SUBAGENT = `${AGY_CYPHER_PREFIX}subagent`;

/** The reasons a turned-off agy tool is denied with: each names the Cypher tool that does it here. */
export const AGY_POINTERS = {
  shell: `run_command is turned off in Cypher. Run shell commands with ${BASH} (Cypher's bash: same sandbox and approvals as the rest of this chat).`,
  task: `Background tasks are turned off in Cypher. Start a long-running command with ${BASH} using \`&\` (it returns at once), wait on it with ${WAIT}, and stop it with \`kill <pid>\` through ${BASH}.`,
  wait: `Antigravity's built-in wait is turned off in Cypher. Wait for commands, CI, or background jobs with ${WAIT}.`,
  // Not "turned off" as a feature: the model told the owner "image generation is turned off in Cypher" after its
  // image-generator subagent was refused (audit A19). The pointer says what is off and where images come from.
  subagent: `Antigravity's own subagents (invoke_subagent and its kind) are turned off in Cypher; nothing else is. Delegate with ${SUBAGENT} (Cypher's subagents run as their own chats; their messaging tools come with it). Images are made with generate_image directly, when this model offers it; if it doesn't, tell the user this model can't make images, not that Cypher turned image generation off.`,
  workflow: `run_workflow is turned off in Cypher. Run scripts with ${BASH}; delegate parallel work with ${SUBAGENT}.`,
  // Timed and recurring work is a Cypher routine (the owner's table, 2026-12-11): a workspace chat
  // saves one itself; any other chat has no routine tools, so the user is asked to create one.
  schedule: (cypherTools: readonly string[]) =>
    cypherTools.includes(SAVE_ROUTINE)
      ? `schedule is turned off in Cypher. Timed, recurring or reminder work is a Cypher routine: save one with ${AGY_CYPHER_PREFIX}${SAVE_ROUTINE}.`
      : "schedule is turned off in Cypher, and this chat cannot set up timed or recurring work. Tell the user this is Cypher's Routines feature: they can create a routine in one of their Cypher workspaces (a workspace chat can save it for them), with the prompt and the schedule you would have used.",
  permission: `Antigravity's permission tools are turned off in Cypher. Ask for file access with ${AGY_CYPHER_PREFIX}request_permission; a command that needs more runs again through ${BASH} with \`escalate\`.`,
  listing: `This tool is turned off in Cypher. List, find and search files with ${BASH} (\`ls\`, \`find\`, \`rg\`).`,
  marketplace: "The plugin marketplace and plugin accounts are not available in Cypher.",
  browser: `There is no browser in Cypher's Antigravity chats. Use search_web, or fetch a page with \`curl\` through ${BASH}.`,
  plan: "Plan mode is not available in Cypher. Write your plan directly in a message, or use update_steps to track steps.",
  memory: (cypherTools: readonly string[]) =>
    cypherTools.includes("memory")
      ? `Antigravity's built-in memory tools are not available in Cypher. Use ${AGY_CYPHER_PREFIX}memory instead.`
      : "Antigravity's built-in memory tools are not available in Cypher. Cypher manages its own memory.",
  bots: "Antigravity's built-in bot tools are not available in Cypher. Use Cypher's Workspace tools instead.",
  computer: (cypherTools: readonly string[]) => {
    const cu = cypherTools.filter((tool) => tool.startsWith("desktop_"));
    return cu.length
      ? `Antigravity's built-in desktop tools are not available in Cypher. Use Cypher's Computer Use tools (${cu.map((tool) => `${AGY_CYPHER_PREFIX}${tool}`).join(", ")}) instead.`
      : "Antigravity's built-in desktop tools are not available in Cypher. Enable Computer Use in Cypher if you need desktop control.";
  },
} as const;

/** Kept for the hook's answer to a call inside one of agy's own subagents (driver.ts). */
export const SUBAGENT_DENIAL = AGY_POINTERS.subagent;

/**
 * agy's tool vocabulary: every tool agy 1.5.25 offers (fixtures/agy-1.5.25-tools.json, recorded
 * 2026-12-11) and the names its registry knows, with the decision the owner agreed (2026-12-11):
 * agy's own where Cypher has none, Cypher's where it has one (agy's denied with a pointer).
 */
export const AGY_POLICY_TOOLS: Record<string, AgyPolicyRow> = {
  // --- agy's own, decided as Pi's twin --------------------------------------------------------------
  read_file: { as: "files", pi: "read", capability: "read", path: ["Path", "AbsolutePath", "FilePath"] },
  // An alias of read_file in agy's registry (listing both is a name conflict).
  view_file: { as: "files", pi: "read", capability: "read", path: ["AbsolutePath", "Path", "FilePath"] },
  write_file: { as: "files", pi: "write", capability: "write", path: ["Path", "TargetFile", "FilePath"] },
  edit_file: { as: "files", pi: "edit", capability: "write", path: ["Path", "TargetFile", "FilePath"] },
  // Not in 1.5.25's registry ("unknown component"); harmless reads kept for older agy versions (R4).
  view_file_outline: { as: "files", pi: "read", capability: "read", path: ["AbsolutePath", "Path", "File"] },
  view_code_item: { as: "files", pi: "read", capability: "read", path: ["File", "AbsolutePath", "Path"] },
  search_web: { as: "tool", pi: "web_search" },
  // "Deprecated and has no effect" in 1.5.25's registry; decided as Pi's web_fetch should it come back.
  read_url_content: { as: "tool", pi: "web_fetch" },
  // A search of remote (Piper) code, not the workspace: its query leaves the machine, as a web search's
  // does. Decided as Pi's web_search through the tool gate (the owner's web setting; asked once per chat,
  // "Allow for this chat" holds), not as a read and not on every call (owner's decision, round 7 A7).
  code_search: { as: "tool", pi: "web_search" },
  // Images and generated audio land in the conversation's artifact folder (agy's own scratch,
  // writable like the workspace: driver.ts `artifactDir`); any reference images are reads.
  generate_image: { as: "image", reads: ["ImagePaths"] },
  generate_music: { as: "image", reads: [] },
  generate_speech: { as: "image", reads: [] },
  // Deprecated file-edit tools kept as writes for older/compatibility registries.
  multi_replace_file_content: { as: "files", pi: "edit", capability: "write", path: ["TargetFile", "Path", "FilePath"] },
  notebook_edit: { as: "files", pi: "edit", capability: "write", path: ["Path", "NotebookPath", "TargetFile"] },
  // MCP resources: Cypher's own server has none; an owner server's go through Pi's tool gate.
  list_resources: { as: "resource", server: ["ServerName"] },
  read_resource: { as: "resource", server: ["ServerName"] },
  // agy's lazy MCP call (unknown to 1.5.25's registry as a component name, but a built-in tool:
  // the binary's callMcpToolTool schema is {ServerName, ToolName, Arguments}, json tags verbatim,
  // read with `strings` 2026-12-11): decided as the call it makes, `mcp_<ServerName>_<ToolName>`
  // with `Arguments` as its input, through the same gate (Cypher's own tool, an owner server's
  // through Pi's tool gate, a run's tool list). A server this chat did not pass asks the owner.
  call_mcp_tool: { as: "mcp-call", ...AGY_MCP_CALLS.call_mcp_tool! },
  // Bookkeeping that touches nothing: the question (its elicitation is the owner's dialog), the live
  // plan (tool-kinds.ts AGY_PLAN_TOOLS, allowed as Claude's TodoWrite), the focus line, the end of a task.
  // A run held to a list (a child, a workspace thread) asks the owner only when it names ask_user.
  ask_question: { as: "allow", pi: "ask_user" },
  update_steps: { as: "allow" },
  update_focus: { as: "allow" },
  finish: { as: "allow" },
  // --- Cypher's: agy's own turned off, the reason names Cypher's tool ------------------------------
  run_command: { as: "deny", reason: AGY_POINTERS.shell },
  command_status: { as: "deny", reason: AGY_POINTERS.shell },
  send_command_input: { as: "deny", reason: AGY_POINTERS.shell },
  // What it reads is not known (a terminal agy's own run_command opened, which is off): denied with
  // the shell pointer rather than a card on every call (owner's recommendation, round 6 A7).
  read_terminal: { as: "deny", reason: AGY_POINTERS.shell },
  manage_task: { as: "deny", reason: AGY_POINTERS.task },
  wait: { as: "deny", reason: AGY_POINTERS.wait },
  invoke_subagent: { as: "deny", reason: AGY_POINTERS.subagent },
  define_subagent: { as: "deny", reason: AGY_POINTERS.subagent },
  manage_subagents: { as: "deny", reason: AGY_POINTERS.subagent },
  send_message: { as: "deny", reason: AGY_POINTERS.subagent },
  manage_inbox: { as: "deny", reason: AGY_POINTERS.subagent },
  swarm: { as: "deny", reason: AGY_POINTERS.subagent },
  post_message: { as: "deny", reason: AGY_POINTERS.subagent },
  read_board: { as: "deny", reason: AGY_POINTERS.subagent },
  swarm_wait: { as: "deny", reason: AGY_POINTERS.subagent },
  run_workflow: { as: "deny", reason: AGY_POINTERS.workflow },
  schedule: { as: "deny", reason: AGY_POINTERS.schedule },
  enter_plan_mode: { as: "deny", reason: AGY_POINTERS.plan },
  exit_plan_mode: { as: "deny", reason: AGY_POINTERS.plan },
  memory_read: { as: "deny", reason: AGY_POINTERS.memory },
  memory_write: { as: "deny", reason: AGY_POINTERS.memory },
  memory_delete: { as: "deny", reason: AGY_POINTERS.memory },
  memory_search: { as: "deny", reason: AGY_POINTERS.memory },
  list_bots: { as: "deny", reason: AGY_POINTERS.bots },
  read_bot_status: { as: "deny", reason: AGY_POINTERS.bots },
  send_bot_message: { as: "deny", reason: AGY_POINTERS.bots },
  answer_bot_decision: { as: "deny", reason: AGY_POINTERS.bots },
  ask_permission: { as: "deny", reason: AGY_POINTERS.permission },
  ask_custom_permission: { as: "deny", reason: AGY_POINTERS.permission },
  list_permissions: { as: "deny", reason: AGY_POINTERS.permission },
  // Retired in 1.5.25 ("deprecated and has no effect"): bash does it, so the model is pointed there.
  list_dir: { as: "deny", reason: AGY_POINTERS.listing },
  grep_search: { as: "deny", reason: AGY_POINTERS.listing },
  find_by_name: { as: "deny", reason: AGY_POINTERS.listing },
  search_marketplace: { as: "deny", reason: AGY_POINTERS.marketplace },
  list_plugin_accounts: { as: "deny", reason: AGY_POINTERS.marketplace },
  browser: { as: "deny", reason: AGY_POINTERS.browser },
  browser_subagent: { as: "deny", reason: AGY_POINTERS.browser },
  webview_browser: { as: "deny", reason: AGY_POINTERS.browser },
  desktop: { as: "deny", reason: AGY_POINTERS.computer },
  computer_sandbox_read: { as: "deny", reason: AGY_POINTERS.computer },
  ask_fg_permission: { as: "deny", reason: AGY_POINTERS.computer },
};

/**
 * Whether a run held to `only` (Pi tool names: a child's profile, a workspace thread's list; the
 * start config's `tools`, which Pi gets as `--tools`) may call this agy tool: the table's Pi twin
 * must be listed (`pi` of a files/tool/allow row; an image is a `write`; Cypher's `mcp_cypher_<x>`
 * is `<x>`; an owner MCP tool or resource needs one of `MCP_REACH`). Bookkeeping with no twin
 * (steps, focus, finish) every run has. A deny row keeps its own reason. A tool the table does
 * not know is outside every list.
 */
export function agyProfileAllows(name: string, only: readonly string[], servers: readonly string[] = []): boolean {
  const cypher = cypherToolName(name);
  if (cypher !== undefined) return only.includes(cypher);
  const row = AGY_POLICY_TOOLS[name];
  if (!row) return Boolean(agyMcpParts(name, servers)) && MCP_REACH.some((tool) => only.includes(tool));
  switch (row.as) {
    case "files":
    case "tool":
      return only.includes(row.pi);
    case "allow":
      return row.pi === undefined || only.includes(row.pi);
    case "image":
      return only.includes("write");
    case "resource":
      return MCP_REACH.some((tool) => only.includes(tool));
    // Decided as the call it makes (AgyPolicy.decide resolves it before this check).
    case "mcp-call":
      return true;
    case "deny":
      return true;
  }
}

/** The agy tools a run held to `only` may call, as the model names them (the deny reason lists them). */
export function agyProfileTools(only: readonly string[], cypherTools: readonly string[]): string[] {
  // Not listed: the turned-off tools (their own pointer) and call_mcp_tool (decided as the call it makes).
  const agy = Object.keys(AGY_POLICY_TOOLS).filter((name) => !["deny", "mcp-call"].includes(AGY_POLICY_TOOLS[name]!.as) && agyProfileAllows(name, only));
  const cypher = cypherTools.filter((name) => only.includes(name)).map((name) => `${AGY_CYPHER_PREFIX}${name}`);
  return [...agy, ...cypher];
}

/** Why a run held to a list may not call `name`: what the model reads, with the tools it does have. */
export function outsideProfileReason(name: string, allowed: readonly string[], agent?: string): string {
  const who = agent ? `the ${agent} subagent's profile` : "this run's profile";
  return `${name} is not available here: ${who} limits it to ${allowed.length ? allowed.join(", ") : "no tools"}. Do the task with those tools, or say in your answer what you could not do and why.`;
}

/** The hook's answer for a library decision (agy hooks: auto_approve, deny, force_ask). */
export type HookAnswer = { decision: "auto_approve" | "deny" | "force_ask"; reason?: string };
export const HOOK_ANSWERS: Record<"allow" | "deny" | "ask", HookAnswer["decision"]> = { allow: "auto_approve", deny: "deny", ask: "force_ask" };

/** The hook's reason when the owner did not answer before agy's hook timeout (the question is withdrawn). */
export function ownerTimeoutReason(waitMs: number): string {
  const minutes = Math.round(waitMs / 60_000);
  const span = minutes >= 120 ? `${Math.round(minutes / 60)} hours` : minutes >= 1 ? `${minutes} minute${minutes === 1 ? "" : "s"}` : `${Math.round(waitMs / 1000)} seconds`;
  return `Permission denied: the user did not answer within ${span}, so the request was withdrawn. Ask again if it is still needed.`;
}

export type HookOptions = {
  /** Aborted when the hook's connection closes (agy timed the hook out or killed it): the owner's question is withdrawn. */
  signal?: AbortSignal;
  /** How long the owner may take, from the installed plugin's hook timeout (the driver's `hookBudget`). */
  ownerWaitMs?: number;
};

const first = (input: Input, keys: string[]): unknown => keys.map((key) => input[key]).find((value) => value !== undefined && value !== "");

const DESKTOP_STEP_MEDIA_READ_TOOLS = new Set(["read_file", "view_file"]);

/**
 * Canonicalize an absolute path via `realpathSync` on the target or nearest existing ancestor,
 * rejecting empty strings, NUL bytes, relative paths, explicit `..` traversal segments, and
 * dangling symlinks.
 */
function canonicalizeSafeAbsolutePath(target: string): string | undefined {
  if (typeof target !== "string" || !target || target.includes("\0") || !isAbsolute(target)) return undefined;
  if (target.split(/[\\/]/).includes("..")) return undefined;
  const normalized = resolve(target);
  const tail: string[] = [];
  let cur = normalized;
  while (true) {
    try {
      const real = realpathSync(cur);
      return tail.length ? join(real, ...tail.reverse()) : real;
    } catch (err: any) {
      if (err?.code !== "ENOENT" && err?.code !== "ENOTDIR") return undefined;
      // Reject dangling symlinks rather than falling through to their parent directory.
      try {
        if (lstatSync(cur).isSymbolicLink()) return undefined;
      } catch {
        // Not a symlink; keep walking up to nearest existing parent.
      }
      const parent = dirname(cur);
      if (parent === cur) return undefined;
      tail.push(basename(cur));
      cur = parent;
    }
  }
}

/**
 * True ONLY when `rawPath` canonicalizes strictly inside `<canonicalArtifactDir>/.system_generated/steps/`.
 * Used exclusively to let a desktop-locked Antigravity sub-runner (`DesktopSubRunner`) read the
 * screenshots / truncated tool outputs `agy` itself wrote from Cypher's MCP tool results.
 */
export function isDesktopStepMediaPath(rawPath: string, artifactDir: string): boolean {
  const canonArtifact = canonicalizeSafeAbsolutePath(artifactDir);
  if (!canonArtifact) return false;
  const expectedStepsDir = join(canonArtifact, ".system_generated", "steps");
  const canonStepsDir = canonicalizeSafeAbsolutePath(join(artifactDir, ".system_generated", "steps"));
  if (!canonStepsDir || canonStepsDir !== expectedStepsDir) return false;
  const canonTarget = canonicalizeSafeAbsolutePath(rawPath);
  if (!canonTarget) return false;
  const rel = relative(expectedStepsDir, canonTarget);
  return Boolean(rel && rel !== "." && !rel.startsWith("..") && !isAbsolute(rel) && canonTarget.startsWith(`${expectedStepsDir}${sep}`));
}

export interface AgyHostInit extends ClaudeHostInit {
  /** The current conversation's artifact folder (agy's own scratch; generate_image writes there). */
  artifactDir?: () => string | undefined;
  /** The run's tool list in Pi's names (start config `tools`: a child's profile, a workspace thread's list); none = the whole set. */
  only?: readonly string[];
  /** The Cypher tools this chat offers over MCP (bare names), for the reason that lists what is left. */
  cypherTools?: () => readonly string[];
  /** The subagent profile's name (a child run: PI_SUBAGENT_AGENT, set by the harness), for that reason. */
  agent?: string;
  /** Optional command decider override for tests; defaults to the shared `policy/decide.ts` `decideCommand`. */
  decideCommand?: typeof decideCommand;
}

export class AgyPolicy extends ClaudePolicy {
  declare readonly init: AgyHostInit;
  /** Decisions already settled in PreToolUse for Cypher's `bash` / `request_permission` (consumed once by the handler). */
  private readonly predecided = new Map<string, Predecided>();

  constructor(init: AgyHostInit) {
    // The card's "Requested by" names this runtime, not the Claude adapter it reuses.
    super({ runtime: "Antigravity", ...init });
  }

  /** Consume a Cypher tool decision already settled in PreToolUse, so the MCP handler does not ask or audit twice. */
  takePredecided(toolUseId: string): Predecided | undefined {
    const hit = this.predecided.get(toolUseId);
    if (hit) this.predecided.delete(toolUseId);
    return hit;
  }

  override forget(toolUseId: string): void {
    super.forget(toolUseId);
    this.predecided.delete(toolUseId);
  }

  override withdrawAll(): void {
    super.withdrawAll();
    this.predecided.clear();
  }

  /**
   * One PreToolUse from agy's hook, answered in agy's words. When the decision needs the owner, the
   * hook WAITS for the owner and answers auto_approve or deny + the policy's reason (N2): agy takes a
   * rejected `request_permission` as "the user rejected this step" and ends its turn with no model
   * text (policyguardian), while a hook deny fails only the call and its reason reaches the model,
   * which goes on — as a denial does on Pi and Claude. Fail closed: the owner's question withdrawn
   * (interrupt, the hook's connection closed) or unanswered by `ownerWaitMs` is a deny.
   */
  async hook(toolCallId: string, name: string, args: unknown, options: HookOptions = {}): Promise<HookAnswer> {
    const out = await this.preToolUse({ hook_event_name: "PreToolUse", tool_name: name, tool_input: args ?? {} }, toolCallId);
    const verdict = (out as any)?.hookSpecificOutput;
    // The Claude adapter always decides; anything else is a refusal (fail closed).
    if (!verdict) return { decision: "deny", reason: "Cypher's permission policy gave no decision." };
    if (verdict.permissionDecision === "ask") return this.ownerDecision(toolCallId, name, args, options);
    const decision = HOOK_ANSWERS[verdict.permissionDecision as "allow" | "deny"] ?? "deny";
    return { decision, ...(decision === "deny" ? { reason: verdict.permissionDecisionReason ?? "Permission denied." } : {}) };
  }

  /** The owner's answer to the question the decision opened, awaited through the record (canUseTool). */
  private async ownerDecision(toolCallId: string, name: string, args: unknown, options: HookOptions): Promise<HookAnswer> {
    const timeout = options.ownerWaitMs && options.ownerWaitMs > 0 ? AbortSignal.timeout(options.ownerWaitMs) : undefined;
    const signals = [options.signal, timeout].filter((item): item is AbortSignal => Boolean(item));
    const signal = signals.length > 1 ? AbortSignal.any(signals) : signals[0];
    const answer = await this.canUseTool(name, agyInput(args), { toolUseID: toolCallId, ...(signal ? { signal } : {}) });
    if (answer.behavior === "allow") return { decision: "auto_approve" };
    if (answer.interrupt) this.init.abort?.();
    const timedOut = Boolean(timeout?.aborted) && !options.signal?.aborted;
    return { decision: "deny", reason: timedOut ? ownerTimeoutReason(options.ownerWaitMs!) : answer.message || "Permission denied." };
  }


  /** One call's decision, by agy's table (see the header). */
  override async decide(name: string, rawInput: Record<string, unknown>, host: RequestHost): Promise<Decision> {
    const decision = await this.decideAgy(...this.resolveCall(name, rawInput), host);
    // A refusal is the policy's rule, as agy's failed call shows it (vector: permission {denied, rule}).
    if (!decision.ok) return { ...decision, permission: { scope: "rule", ...(decision.permission ?? {}), outcome: "denied" } };
    return decision;
  }

  /**
   * agy's lazy MCP call as the call it makes: `call_mcp_tool {ServerName, ToolName, Arguments}` is
   * `mcp_<ServerName>_<ToolName>` with `Arguments`, when the server is Cypher's or one this chat
   * passed and both names are readable; anything else stays `call_mcp_tool` (the owner decides).
   */
  private resolveCall(name: string, rawInput: Record<string, unknown>): [string, Record<string, unknown>] {
    // The same resolution as the transcript's and driver's MCP bridge check (tool-kinds.ts agyResolvedCall).
    return agyResolvedCall(name, rawInput, this.init.servers ?? []);
  }

  private async decideAgy(name: string, rawInput: Record<string, unknown>, host: RequestHost): Promise<Decision> {
    const input = agyInput(rawInput);
    // A run held to a list (a child's profile, a workspace thread's tools) gets nothing outside it,
    // as Pi's `--tools` gives it nothing else: denied with the tools it does have.
    const only = this.init.only;
    if (only && !agyProfileAllows(name, only, this.init.servers ?? [])) {
      if (this.allowsDesktopStepMediaRead(name, input, only)) return { ok: true };
      const reason = outsideProfileReason(name, agyProfileTools(only, this.init.cypherTools?.() ?? []), this.init.agent);
      return { ok: false, reason, permission: { outcome: "denied", scope: "rule" } };
    }
    const cypherTool = cypherToolName(name);
    if (cypherTool !== undefined) {
      // Decide `bash`, `wait`, and `request_permission` inside PreToolUse (24-hour owner wait budget,
      // hook-watchdog paused while a card is open) so approvals never stall inside MCP execution.
      // Both eager (`mcp_cypher-antigravity_cypher_*` / `mcp_cypher_*`) and lazy (`call_mcp_tool`) arrive here.
      if (cypherTool === "bash") return this.cypherBash(input, host);
      if (cypherTool === "wait") return this.cypherWait(input, host);
      if (cypherTool === "request_permission") return this.cypherRequestPermission(input, host);
      return { ok: true };
    }
    const row = AGY_POLICY_TOOLS[name];
    if (!row) {
      const parts = agyMcpParts(name, this.init.servers ?? []);
      if (parts) return this.tool(`mcp__${parts.server}__${parts.tool}`, input, host);
      return this.owner(name, input, host, "it is an Antigravity tool Cypher has no rule for");
    }
    switch (row.as) {
      case "allow":
        return { ok: true };
      case "deny":
        return { ok: false, reason: pointerText(row.reason, this.init.cypherTools?.() ?? []), permission: { outcome: "denied", scope: "rule" } };
      case "tool":
        return this.tool(row.pi, input, host);
      case "files": {
        const path = first(input, row.path) ?? row.defaultPath;
        if (typeof path !== "string") return this.owner(name, input, host, "Cypher cannot read which file it touches");
        return this.files(row.pi, [{ capability: row.capability, path }], host);
      }
      case "image":
        return this.image(row, name, input, host);
      case "mcp-call": {
        // Not resolved (resolveCall): an unreadable call or a server this chat did not pass.
        const server = first(input, row.server);
        const why = typeof server === "string" && first(input, row.tool) ? `it calls a tool on the MCP server ${server}, which is not one of this chat's` : "Cypher cannot read which MCP tool it calls";
        return this.owner(name, input, host, why);
      }
      case "resource": {
        const server = first(input, row.server);
        if (typeof server !== "string") return this.owner(name, input, host, "Cypher cannot read which MCP server it reaches");
        // Cypher's own server publishes no resources: nothing to read there.
        if (isCypherServer(server)) return { ok: true };
        // A server this chat did not pass to agy: Cypher has no rule for it, the owner decides.
        if (!(this.init.servers ?? []).includes(server)) return this.owner(name, input, host, `it reaches the MCP server ${server}, which is not one of this chat's`);
        return this.tool(`mcp__${server}__${name}`, input, host);
      }
    }
  }

  /**
   * Narrow exception for desktop-locked runs (`DesktopSubRunner`): `agy` writes MCP image results
   * and truncated tool outputs to `<artifactDir>/.system_generated/steps/<N>/...` and inspects them
   * with `read_file` / `view_file`. Allow read-only inspection strictly inside this conversation's
   * own `.system_generated/steps/` directory without opening an approval card.
   */
  private allowsDesktopStepMediaRead(name: string, input: Input, only: readonly string[]): boolean {
    if (!DESKTOP_STEP_MEDIA_READ_TOOLS.has(name)) return false;
    if (!only.some((tool) => tool.startsWith("desktop_"))) return false;
    const row = AGY_POLICY_TOOLS[name];
    if (!row || row.as !== "files" || row.capability !== "read") return false;
    const artifactDir = this.init.artifactDir?.();
    if (typeof artifactDir !== "string" || !artifactDir) return false;
    const rawPath = first(input, row.path);
    if (typeof rawPath !== "string" || !rawPath) return false;
    return isDesktopStepMediaPath(rawPath, artifactDir);
  }

  /**
   * generate_image: a write of the new image into the conversation's artifact folder (agy's own
   * scratch, writable like the workspace) and a read of every reference image it is given. With no
   * artifact folder known, Cypher cannot tell where it writes: the owner decides.
   */
  private async image(row: Extract<AgyPolicyRow, { as: "image" }>, name: string, input: Input, host: RequestHost): Promise<Decision> {
    const dir = this.init.artifactDir?.();
    if (!dir) return this.owner(name, input, host, "Cypher cannot tell where it writes the image");
    const reads = row.reads.flatMap((key) => (Array.isArray(input[key]) ? (input[key] as unknown[]) : typeof input[key] === "string" ? [input[key]] : []));
    if (reads.some((path) => typeof path !== "string" || !path)) return this.owner(name, input, host, "Cypher cannot read which file it touches");
    return this.files("write", [{ capability: "write", path: dir }, ...(reads as string[]).map((path) => ({ capability: "read" as const, path }))], host);
  }

  /** Decide `mcp_cypher_bash` inside PreToolUse and stash the result once for `checked-tools.ts` `runBash`. */
  private async cypherBash(input: Input, host: RequestHost): Promise<Decision> {
    const st = this.init.permissions();
    await st.syncLevel();
    const command = String(input.command ?? "");
    const callId = host.toolCallId ?? "";
    if (!st.enforcing) {
      if (st.floorOnly) {
        const held = await st.fullAccessCommand(command, this.init.cwd, host);
        if (!held.ok) return { ok: false, reason: held.reason, permission: { outcome: "denied" }, abort: held.abort };
      }
      if (callId) this.predecided.set(callId, { kind: "bash-full-access" });
      return { ok: true };
    }
    const escalate =
      input.escalate && typeof input.escalate === "object"
        ? (input.escalate as { label?: string; reason?: string; patterns?: string[][] })
        : undefined;
    const decider = this.init.decideCommand ?? decideCommand;
    const decided = await decider(st, command, this.init.cwd, escalate, this.init.branch(), () => host);
    if (!decided.ok) {
      return {
        ok: false,
        reason: decided.reason,
        permission: { outcome: "denied", ...(decided.purpose ? { purpose: decided.purpose } : {}) },
        abort: decided.abort,
      };
    }
    if (callId) this.predecided.set(callId, { kind: "bash", decision: decided });
    return { ok: true, ...(decided.outside ? { permission: decided.outside.record as ToolPermission } : {}) };
  }

  /** Decide Cypher's `wait` tool inside PreToolUse and stash the result once for its handler. */
  private async cypherWait(input: Input, host: RequestHost): Promise<Decision> {
    const command = typeof input.command === "string" && input.command.trim().length > 0 ? input.command : undefined;
    const hasPid = typeof input.pid === "number" && Number.isInteger(input.pid) && input.pid > 0;
    const hasDuration = input.duration !== undefined;
    const callId = host.toolCallId ?? "";
    // Let the tool handler report mutually-exclusive or missing-target validation errors cleanly,
    // and let pure `duration` countdowns run without shell/file permission checks.
    const modeCount = Number(Boolean(command)) + Number(hasPid) + Number(hasDuration);
    if (modeCount !== 1 || hasDuration) return { ok: true };
    const st = this.init.permissions();
    await st.syncLevel();
    if (command) {
      if (!st.enforcing) {
        if (st.floorOnly) {
          const held = await st.fullAccessCommand(command, this.init.cwd, host);
          if (!held.ok) return { ok: false, reason: held.reason, permission: { outcome: "denied" }, abort: held.abort };
        }
        if (callId) this.predecided.set(callId, { kind: "wait-command-full-access" });
        return { ok: true };
      }
      const escalate =
        input.escalate && typeof input.escalate === "object"
          ? (input.escalate as { label?: string; reason?: string; patterns?: string[][] })
          : undefined;
      const decider = this.init.decideCommand ?? decideCommand;
      const decided = await decider(st, command, this.init.cwd, escalate, this.init.branch(), () => host);
      if (!decided.ok) {
        return {
          ok: false,
          reason: decided.reason,
          permission: { outcome: "denied", ...(decided.purpose ? { purpose: decided.purpose } : {}) },
          abort: decided.abort,
        };
      }
      if (callId) this.predecided.set(callId, { kind: "wait-command", decision: decided });
      return { ok: true, ...(decided.outside ? { permission: decided.outside.record as ToolPermission } : {}) };
    }
    const logPath = typeof input.log_path === "string" && input.log_path.trim().length > 0 ? input.log_path : undefined;
    if (!logPath) {
      if (callId) this.predecided.set(callId, { kind: "wait-pid" });
      return { ok: true };
    }
    const requests = [{ capability: "read" as const, path: logPath }];
    if (!st.enforcing) {
      if (st.floorOnly) {
        const held = await st.fullAccessFiles(requests, { tool: "wait", toolCallId: callId }, host);
        if (!held.ok) return { ok: false, reason: held.reason, permission: { outcome: "denied" }, abort: held.abort };
      }
      if (callId) this.predecided.set(callId, { kind: "wait-pid" });
      return { ok: true };
    }
    const auth = await st.authorize(requests, { tool: "wait", toolCallId: callId }, host);
    if (!auth.ok) return { ok: false, reason: auth.reason, permission: { outcome: "denied" }, abort: auth.abort };
    if (callId) this.predecided.set(callId, { kind: "wait-pid", approved: auth.approved, record: auth.record });
    return { ok: true, ...(auth.record ? { permission: auth.record as ToolPermission } : {}) };
  }

  /** Decide `mcp_cypher_request_permission` inside PreToolUse and stash the outcome once for its handler. */
  private async cypherRequestPermission(input: Input, host: RequestHost): Promise<Decision> {
    const st = this.init.permissions();
    await st.syncLevel();
    const capability = input.capability === "write" ? "write" : "read";
    const paths = Array.isArray(input.paths) ? input.paths.filter((path): path is string => typeof path === "string") : [];
    const reason = typeof input.reason === "string" ? input.reason : undefined;
    const outcome = await st.requestPermission({ capability, paths, reason }, host);
    const callId = host.toolCallId ?? "";
    if (!outcome.ok) {
      return { ok: false, reason: outcome.text, permission: { outcome: "denied" }, abort: outcome.abort };
    }
    if (callId) this.predecided.set(callId, { kind: "request_permission", outcome });
    return { ok: true, ...(outcome.record ? { permission: outcome.record as ToolPermission } : {}) };
  }

  /** The owner decides every call of a tool Cypher cannot check (an unknown agy tool, an unreadable path). */
  private async owner(name: string, input: Input, host: RequestHost, why: string): Promise<Decision> {
    const st = this.init.permissions();
    const held: FloorHit = { id: "owner-rule", reason: why, detail: name };
    const outcome = await st.requestToolUse(name, input, host, { held, asksEveryCall: true });
    return outcome.ok ? { ok: true, permission: { outcome: "allowed", scope: "once" } } : { ok: false, reason: outcome.reason, permission: { outcome: "denied" } };
  }
}
