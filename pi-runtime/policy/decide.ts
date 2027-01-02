/**
 * The shared command decision (`decideCommand`) with zero npm dependencies, so both the Pi/Claude
 * checked bash tool (`tools/checked-tools.ts`) and the Antigravity PreToolUse hook
 * (`agy-driver/policy-host.ts`) run the exact same decision logic without duplicating code or
 * pulling Pi's package tree into unit tests.
 */
import { describePattern } from "./commands.ts";
import type { Approved, LineAssessment, PermissionRecord, Permissions } from "./core.ts";
import type { RequestHost } from "./host.ts";

/** What the policy decided for a command: refused (why), sandboxed, or outside the sandbox (why, the record). */
export type CommandDecision =
  | { ok: false; reason: string; purpose?: string; abort?: boolean }
  | { ok: true; outside?: { note: string; record: PermissionRecord } };

/**
 * A Cypher tool decision already settled in Antigravity's PreToolUse hook (which has a 24-hour
 * owner wait budget, unlike agy's 3-minute MCP tools/call cap) and handed once to the tool handler.
 */
export type Predecided =
  | { kind: "bash"; decision: CommandDecision }
  | { kind: "bash-full-access" }
  | { kind: "wait-command"; decision: CommandDecision }
  | { kind: "wait-command-full-access" }
  | { kind: "wait-pid"; approved?: Approved; record?: PermissionRecord }
  | { kind: "request_permission"; outcome: Awaited<ReturnType<Permissions["requestPermission"]>> };

/**
 * The bash tool's decision for one command, without running it: the deny rules, the owner's
 * denials and the floor, rule-allowed and inspecting lines, an escalation's review (the judge,
 * then the owner). Pi's and Claude's `bash` run it before their command; the Antigravity hook
 * runs it for `mcp_cypher_bash` before MCP execution so owner approvals never hit agy's 3-minute
 * MCP request cap.
 */
export async function decideCommand(
  st: Permissions,
  command: string,
  cwd: string,
  escalate: { label?: string; reason?: string; patterns?: string[][] } | undefined,
  branch: unknown,
  request: () => RequestHost,
): Promise<CommandDecision> {
  st.setTurn(branch as never);
  // Assess once when available (real Permissions; unit test stubs may omit `refresh`/`assess`)
  // and reuse the assessment across checkCommand, gateLine and requestEscalation.
  let line: LineAssessment | undefined;
  if (typeof st.refresh === "function" && typeof st.assess === "function" && st.enforcing) {
    st.refresh();
    line = st.assess(command, cwd);
  }
  const check = st.checkCommand(command, cwd, { escalated: escalate !== undefined, ...(line ? { line } : {}) });
  const purpose = escalate?.label?.trim() || undefined;
  if (check.kind === "deny") {
    st.audit.write({ tool: "bash", command, capability: "escalate", decision: "deny", decidedBy: "rule", reason: check.reason });
    return { ok: false, reason: check.reason, purpose };
  }
  // Outside the sandbox: commands the user allowed, or this one if the
  // user approves the agent's request now.
  let ranOutside: { note: string; record: PermissionRecord } | undefined;
  // Every path consults the owner's denials and the floor (round 6, W1, core.ts `gate`): a rule-allowed line
  // that is held is reviewed as an escalation; a sandboxed one is refused with what holds it.
  const held =
    check.kind === "outside"
      ? await st.gateLine("bash:outside", command, cwd, line)
      : !escalate
        ? await st.gateLine("bash:sandbox", command, cwd, line)
        : undefined;
  if (held && check.kind !== "outside" && !escalate) {
    const reason = held.review
      ? `Permission denied: ${held.reason} (${held.detail}). Run it again with \`escalate\` to have it reviewed.`
      : `Permission denied: ${held.reason} (${held.detail}). Only the user can allow this: run it again with \`escalate\` to ask them.`;
    st.audit.write({ tool: "bash", command, capability: "escalate", decision: "deny", decidedBy: "policy", reason, prompted: false });
    return { ok: false, reason, purpose };
  }
  if (check.kind === "outside" && !held) {
    const rules = [...new Set(check.rules.map((rule) => describePattern(rule.match)))];
    st.audit.write({ tool: "bash", command, capability: "escalate", decision: "allow", decidedBy: rules.length ? "rule" : "inspect", tier: check.tier, prompted: false });
    const why = [...(check.inspected ? ["it only inspects"] : []), ...(rules.length ? [`allowed by ${rules.map((rule) => `\`${rule}\``).join(", ")}`] : [])];
    ranOutside = {
      note: why.join("; "),
      record: { outcome: "outside", scope: "rule", rule: rules.length ? rules.join(", ") : "inspection", purpose: check.rules.find((rule) => rule.label)?.label },
    };
  } else if (escalate || held) {
    const outcome = await st.requestEscalation(
      command,
      escalate ?? { label: purpose ?? "a command your rules allow", reason: `${held!.reason}: ${held!.detail}` },
      request(),
      line ? { line } : {},
    );
    if (!outcome.ok) return { ok: false, reason: outcome.reason, purpose, ...(outcome.abort ? { abort: true } : {}) };
    const by = outcome.by === "judge" ? " by the reviewing model" : "";
    ranOutside = {
      note:
        outcome.scope === "once"
          ? `approved once${by}${outcome.by === "judge" ? " (it remembers this kind of command for the chat)" : ""}${outcome.onceOnly ? `; no rule could cover it, because ${outcome.onceOnly}. Next time, escalate only the command that needs it and do the rest in the sandbox` : ""}`
          : outcome.scope === "rule"
            ? "allowed by an approval given meanwhile"
            : outcome.scope === "task"
              ? "approved for this task: commands like it with the same danger run until the user's next message"
              : outcome.scope === "project"
                ? `approved always in ${st.projectName}`
                : `approved ${outcome.scope === "chat" ? "for this chat" : "always"}`,
      record: { outcome: "outside", scope: outcome.scope === "project" ? "always" : outcome.scope === "task" ? "once" : outcome.scope, purpose },
    };
  }
  return { ok: true, ...(ranOutside ? { outside: ranOutside } : {}) };
}
