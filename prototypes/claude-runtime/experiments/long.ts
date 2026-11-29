// Long-running risks, each its own process so they can run in parallel:
//   node experiments/long.ts exec15    — 15-minute MCP exec, stdout reaches the side channel live (e3a)
//   node experiments/long.ts wait10    — canUseTool answers after 10.5 minutes (e2c)
//   node experiments/long.ts parallel  — two concurrent subagent calls of different durations (e3b)
//   node experiments/long.ts parallel-ro — same, with the subagent tool annotated readOnlyHint (see RESULTS)
//   node experiments/long.ts hookwait  — PreToolUse hook answers after 75 s (default hook timeout?)
import { JsonlLog } from "../lib/log.ts";
import { PolicyService } from "../lib/policy.ts";
import { Session, assistantText } from "../lib/session.ts";

const mode = process.argv[2];
const log = new JsonlLog(`long-${mode}`);
const policy = new PolicyService(log);
let prompt = "";
let timeoutMs = 25 * 60_000;
const opts: Record<string, unknown> = {};

if (mode === "exec15") {
  const cmd = 'for i in $(seq 1 90); do echo "tick $i $(date +%s)"; sleep 10; done; echo finished';
  prompt = `Call the tool mcp__cypher__exec exactly once with command: ${cmd}\nThen reply with only the last line of its output.`;
} else if (mode === "wait10") {
  policy.rules.push({ tool: "mcp__cypher__exec", via: "canUseTool", action: { kind: "allow" }, delayMs: 10.5 * 60_000 });
  prompt = "Call the tool mcp__cypher__exec exactly once with command: echo approved-after-wait\nThen reply with only its output.";
} else if (mode === "hookwait") {
  // PreToolUse answers after 75 s with no matcher timeout set: does the hook time out, and then what?
  policy.rules.push({ tool: "mcp__cypher__exec", via: "PreToolUse", action: { kind: "deny", message: "policy: denied after a long wait" }, delayMs: 75_000 });
  prompt = "Call the tool mcp__cypher__exec exactly once with command: echo hook-wait\nThen reply with only its output or the error.";
  timeoutMs = 5 * 60_000;
} else if (mode === "parallel" || mode === "parallel-ro") {
  if (mode === "parallel-ro") process.env.RR_SUBAGENT_READONLY = "1";
  prompt =
    "In ONE assistant message, issue TWO tool calls to mcp__cypher__subagent at the same time (parallel): " +
    'name "a" task "count apples" seconds 20, and name "b" task "count pears" seconds 60. ' +
    "After both return, reply with both results in one line.";
  timeoutMs = 5 * 60_000;
} else {
  console.error("mode?");
  process.exit(2);
}

const s = new Session({ log, policy, options: opts as any });
log.note(`start ${mode} pid=${process.pid}`);
try {
  const { result } = await s.turn(prompt, timeoutMs);
  log.note("result", { subtype: result.subtype, text: assistantText(s), ms: result.duration_ms, cost: result.total_cost_usd });
} catch (e) {
  log.note("error", { error: String(e) });
}
s.close();
await s.done;
console.log(log.path);
