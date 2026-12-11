/**
 * The permission library's Antigravity host adapter (docs/design/antigravity.md §Q3, runtimes.md
 * §5.1/§5.2). It is the Claude adapter (claude-driver/claude-host.ts `ClaudePolicy`: the records
 * per call id, the hook's early answer when the owner is asked, the later permission request
 * waiting on that decision, no record = deny) with agy's vocabulary:
 *
 * - The plugin's PreToolUse hook (hook-bridge.mjs → the driver's socket) is `preToolUse`; its
 *   allow / deny / ask become agy's `auto_approve` / `deny` / `force_ask` (`hookAnswer`).
 * - ACP `session/request_permission` is `canUseTool` (the decision recorded for that toolCallId).
 * - Each agy tool is decided as its Pi twin by ONE table (`AGY_POLICY_TOOLS`): a file tool as Pi's
 *   file tool (`authorize`), `run_command` as Pi's bash (`decideCommand`, the same function Pi's
 *   bash runs), web tools as Pi's tool gate, agy's own subagents denied (Cypher's subagent tool
 *   instead), the question tool allowed (its elicitation is the owner's dialog). A tool the table
 *   does not know asks the owner every call (R4): Cypher cannot check what it cannot read.
 * - Cypher's own MCP tools (`mcp_cypher_<tool>`) are allowed here; their handlers decide at
 *   execution, as on Claude. Owner MCP tools (`mcp_<server>_<tool>`) go through Pi's tool gate
 *   under their Claude name (`mcp__<server>__<tool>`), so settings name them once for both.
 */
import { ClaudePolicy } from "../claude-driver/claude-host.ts";
import type { ClaudeHostInit } from "../claude-driver/claude-host.ts";
import type { FloorHit } from "../policy/floor.ts";
import type { RequestHost } from "../policy/host.ts";
import { AGY_CYPHER_PREFIX, agyInput, agyMcpParts } from "./tool-kinds.ts";

type Decision = Awaited<ReturnType<ClaudePolicy["decide"]>>;
type Input = Record<string, unknown>;

/** How the policy decides one agy tool: as which Pi tool, from which args (first key present wins). */
export type AgyPolicyRow =
  | { as: "files"; pi: string; capability: "read" | "write"; path: string[]; defaultPath?: string }
  | { as: "command"; command: string[]; bypass: string[]; label: string[] }
  | { as: "tool"; pi: string }
  | { as: "allow" }
  | { as: "deny"; reason: string };

export const SUBAGENT_DENIAL = "Use Cypher's subagent tool.";

/**
 * agy's tool vocabulary (1.5.25; names from the probes and agy's binary strings, R4). Arg names
 * not recorded live are listed as candidates; a file tool whose path cannot be read asks the owner.
 */
export const AGY_POLICY_TOOLS: Record<string, AgyPolicyRow> = {
  read_file: { as: "files", pi: "read", capability: "read", path: ["Path", "AbsolutePath", "FilePath"] },
  view_file: { as: "files", pi: "read", capability: "read", path: ["AbsolutePath", "Path", "FilePath"] },
  write_file: { as: "files", pi: "write", capability: "write", path: ["Path", "TargetFile", "FilePath"] },
  edit_file: { as: "files", pi: "edit", capability: "write", path: ["Path", "TargetFile", "FilePath"] },
  list_directory: { as: "files", pi: "ls", capability: "read", path: ["DirectoryPath", "Path"], defaultPath: "." },
  search_files: { as: "files", pi: "grep", capability: "read", path: ["SearchPath", "DirectoryPath", "Path"], defaultPath: "." },
  // R4 (2026-12-10): agy 1.5.25's own read-only tool names (its prompt: "use specialized tools such as
  // grep_search, find_by_name, view_file, … and list_dir"; arg names from its schema structs where the
  // binary has them, else candidates). No default path: a call whose path cannot be read asks the owner.
  list_dir: { as: "files", pi: "ls", capability: "read", path: ["DirectoryPath", "Path"] },
  grep_search: { as: "files", pi: "grep", capability: "read", path: ["SearchPath", "SearchDirectory", "Path"] },
  find_by_name: { as: "files", pi: "find", capability: "read", path: ["SearchDirectory", "SearchPath", "Path"] },
  view_file_outline: { as: "files", pi: "read", capability: "read", path: ["AbsolutePath", "Path", "File"] },
  view_code_item: { as: "files", pi: "read", capability: "read", path: ["File", "AbsolutePath", "Path"] },
  run_command: { as: "command", command: ["CommandLine", "Command"], bypass: ["BypassSandbox"], label: ["toolSummary"] },
  search_web: { as: "tool", pi: "web_search" },
  read_url_content: { as: "tool", pi: "web_fetch" },
  read_url: { as: "tool", pi: "web_fetch" },
  ask_question: { as: "allow" },
  // The live plan (tool-kinds.ts AGY_PLAN_TOOLS): bookkeeping that touches nothing, allowed as
  // Claude's TodoWrite is (claude-host.ts). agy's own policy runs it unasked too (recorded 2026-12-11).
  update_steps: { as: "allow" },
  invoke_subagent: { as: "deny", reason: SUBAGENT_DENIAL },
  send_message: { as: "deny", reason: SUBAGENT_DENIAL },
};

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

export interface AgyHostInit extends ClaudeHostInit {
  /** tools/checked-tools.ts `decideCommand` (loaded on first use when left out: it pulls in Pi's tool factories). */
  decideCommand?: typeof import("../tools/checked-tools.ts").decideCommand;
  /** The chat's sandbox level (start config `sandbox`): agy's own sandbox cannot hold a command to read-only. */
  sandbox?: () => string | null | undefined;
}

export class AgyPolicy extends ClaudePolicy {
  declare readonly init: AgyHostInit;

  constructor(init: AgyHostInit) {
    super(init);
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
    const decision = await this.decideAgy(name, rawInput, host);
    // A refusal is the policy's rule, as agy's failed call shows it (vector: permission {denied, rule}).
    if (!decision.ok) return { ...decision, permission: { scope: "rule", ...(decision.permission ?? {}), outcome: "denied" } };
    return decision;
  }

  private async decideAgy(name: string, rawInput: Record<string, unknown>, host: RequestHost): Promise<Decision> {
    const input = agyInput(rawInput);
    if (name.startsWith(AGY_CYPHER_PREFIX)) return { ok: true };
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
        return { ok: false, reason: row.reason, permission: { outcome: "denied", scope: "rule" } };
      case "tool":
        return this.tool(row.pi, input, host);
      case "files": {
        const path = first(input, row.path) ?? row.defaultPath;
        if (typeof path !== "string") return this.owner(name, input, host, "Cypher cannot read which file it touches");
        return this.files(row.pi, [{ capability: row.capability, path }], host);
      }
      case "command":
        return this.command(row, rawInput, host);
    }
  }

  /**
   * agy's `run_command` as Pi's bash: in agy's sandbox unless it asks to bypass it (Pi's `escalate`),
   * decided by the very function Pi's bash runs. On `read-only` agy's sandbox still lets the command
   * write, so every command is reviewed as an escalation there (antigravity.md §Q4).
   */
  private async command(row: Extract<AgyPolicyRow, { as: "command" }>, input: Input, host: RequestHost): Promise<Decision> {
    const st = this.init.permissions();
    await st.syncLevel();
    const command = String(first(input, row.command) ?? "");
    if (!st.enforcing) {
      if (!st.floorOnly) return { ok: true };
      const held = await st.fullAccessCommand(command, this.init.cwd, host);
      return held.ok ? { ok: true } : { ok: false, reason: held.reason, permission: { outcome: "denied" } };
    }
    const bypass = first(input, row.bypass) === true;
    const label = String(first(input, row.label) ?? "").trim();
    const readOnly = (this.init.sandbox?.() ?? undefined) === "read-only";
    const escalate = bypass
      ? { label: label || "Antigravity asks to run this outside its sandbox" }
      : readOnly
        ? { label: label || "a command in a read-only chat", reason: "Antigravity's sandbox cannot keep a command from writing" }
        : undefined;
    // Loaded on first use: the checked tools pull in Pi's tool factories (the bundle's npm tree).
    const decideCommand = this.init.decideCommand ?? (await import("../tools/checked-tools.ts")).decideCommand;
    const decided = await decideCommand(st, command, this.init.cwd, escalate, this.init.branch(), () => host);
    if (!decided.ok) return { ok: false, reason: decided.reason, permission: { outcome: "denied" } };
    return { ok: true, permission: decided.outside ? (decided.outside.record as never) : { outcome: "allowed", scope: "rule" } };
  }

  /** The owner decides every call of a tool Cypher cannot check (an unknown agy tool, an unreadable path). */
  private async owner(name: string, input: Input, host: RequestHost, why: string): Promise<Decision> {
    const st = this.init.permissions();
    const held: FloorHit = { id: "owner-rule", reason: why, detail: name };
    const outcome = await st.requestToolUse(name, input, host, { held, asksEveryCall: true });
    return outcome.ok ? { ok: true, permission: { outcome: "allowed", scope: "once" } } : { ok: false, reason: outcome.reason, permission: { outcome: "denied" } };
  }
}
