// Stub policy service: the single place every permission decision goes through.
// Both entry points (canUseTool and the PreToolUse hook) call `decide()`; it logs the
// request and answers from a small rule list (first match wins).
import type { CanUseTool, HookCallback, PermissionResult } from "@anthropic-ai/claude-agent-sdk";
import type { JsonlLog } from "./log.ts";

export type Action =
  | { kind: "allow" }
  | { kind: "deny"; message: string }
  | { kind: "rewrite"; patch: Record<string, unknown> }
  | { kind: "ask" } // hook only: force the permission prompt, i.e. canUseTool
  | { kind: "pass" }; // hook only: no opinion, let the normal permission flow (canUseTool) run

export type Rule = {
  /** Tool name match (exact, or a RegExp). */
  tool: string | RegExp;
  /** Optional predicate on the input. */
  when?: (input: Record<string, unknown>) => boolean;
  /** Which entry point the rule applies to (default both). */
  via?: "canUseTool" | "PreToolUse";
  action: Action;
  /** Artificial delay before answering, ms (simulates the owner answering on the phone). */
  delayMs?: number;
};

export class PolicyService {
  rules: Rule[];
  defaultCanUseTool: Action = { kind: "allow" };
  defaultHook: Action = { kind: "pass" };
  seq = 0;
  log: JsonlLog;
  constructor(log: JsonlLog, rules: Rule[] = []) {
    this.log = log;
    this.rules = rules;
  }

  async decide(via: "canUseTool" | "PreToolUse", tool: string, input: Record<string, unknown>, meta: unknown): Promise<Action> {
    const id = ++this.seq;
    const t = Date.now();
    this.log.write("policy.request", { id, via, tool, input, meta });
    const rule = this.rules.find(
      (r) => (!r.via || r.via === via) && (typeof r.tool === "string" ? r.tool === tool : r.tool.test(tool)) && (!r.when || r.when(input)),
    );
    const action = rule?.action ?? (via === "canUseTool" ? this.defaultCanUseTool : this.defaultHook);
    if (rule?.delayMs) {
      this.log.write("policy.waiting", { id, via, tool, delayMs: rule.delayMs });
      await new Promise((r) => setTimeout(r, rule.delayMs));
    }
    this.log.write("policy.decision", { id, via, tool, action, waitedMs: Date.now() - t });
    return action;
  }

  canUseTool: CanUseTool = async (toolName, input, options) => {
    const a = await this.decide("canUseTool", toolName, input, {
      toolUseID: (options as any).toolUseID,
      mcpServer: options.mcpServer,
      blockedPath: options.blockedPath,
      decisionReason: (options as any).decisionReason,
      suggestions: options.suggestions,
    });
    const r: PermissionResult =
      a.kind === "deny"
        ? { behavior: "deny", message: a.message }
        : a.kind === "rewrite"
          ? { behavior: "allow", updatedInput: { ...input, ...a.patch } }
          : { behavior: "allow", updatedInput: input };
    return r;
  };

  preToolUse: HookCallback = async (hookInput, toolUseID) => {
    if (hookInput.hook_event_name !== "PreToolUse") return {};
    const input = (hookInput.tool_input ?? {}) as Record<string, unknown>;
    const a = await this.decide("PreToolUse", hookInput.tool_name, input, { toolUseID, mcp_server: (hookInput as any).mcp_server });
    if (a.kind === "pass") return {};
    if (a.kind === "ask") return { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "ask" } };
    if (a.kind === "deny")
      return { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: a.message } };
    if (a.kind === "rewrite")
      return { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "allow", updatedInput: { ...input, ...a.patch } } };
    return { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "allow" } };
  };
}
