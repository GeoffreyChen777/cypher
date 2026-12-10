// The Cypher plugin's PreToolUse hook body (docs/design/antigravity.md §Q2, §Q3 layer 1):
// agy-plugin/scripts/gate.sh execs `$CYPHER_AGY_NODE $CYPHER_AGY_HOOK` with agy's hook JSON on
// stdin; this forwards it to the chat's driver over its socket ($CYPHER_AGY_SOCKET) and prints
// the driver's decision (auto_approve | deny | force_ask).
//
// Fixed, tiny, no dependencies: ANY failure here (no socket, a dead or hung driver, a reply that
// is not a decision, bad stdin) prints `deny`, never `allow`. agy treats a hook that cannot run at
// all as "no opinion" (it fails open), which the driver's own layers 2 and 4 catch.
import { connect } from "node:net";

const DENY = (reason) => JSON.stringify({ decision: "deny", reason: `Cypher policy: ${reason}` });
// Never `allow` (agy's "no opinion", which runs workspace writes unasked): inside Cypher, Cypher decides.
const DECISIONS = new Set(["auto_approve", "deny", "force_ask"]);
// Under agy's own hook timeout: the driver passes it from the installed plugin's hooks.json (driver.ts
// `hookBudget`; 24 h since plugin 1.0.2), because the owner's question is answered inside the hook (N2).
// Without it, plugin 1.0.1's 600 s less a margin.
const TIMEOUT_MS = Number(process.env.CYPHER_AGY_HOOK_TIMEOUT_MS || 590_000);

let done = false;
function finish(text) {
  if (done) return;
  done = true;
  process.stdout.write(text, () => process.exit(0));
}

const timer = setTimeout(() => finish(DENY("the permission check timed out.")), TIMEOUT_MS);
timer.unref?.();

let stdin = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => (stdin += chunk));
process.stdin.on("error", () => finish(DENY("the hook's input could not be read.")));
process.stdin.on("end", () => {
  let input;
  try {
    input = JSON.parse(stdin);
  } catch {
    return finish(DENY("the hook's input is not JSON."));
  }
  const path = process.env.CYPHER_AGY_SOCKET;
  if (!path) return finish(DENY("no driver socket."));
  const socket = connect(path);
  let buffer = "";
  socket.setEncoding("utf8");
  socket.on("connect", () => socket.write(`${JSON.stringify({ id: 1, type: "hook", input })}\n`));
  socket.on("data", (chunk) => {
    buffer += chunk;
    const at = buffer.indexOf("\n");
    if (at < 0) return;
    let reply;
    try {
      reply = JSON.parse(buffer.slice(0, at));
    } catch {
      return finish(DENY("the driver's answer is not JSON."));
    }
    socket.destroy();
    // Anything but auto_approve / deny / force_ask (agy's `allow` included) is a deny.
    if (!reply || !DECISIONS.has(reply.decision)) return finish(DENY(reply?.error ? `the driver failed: ${reply.error}` : "no decision."));
    finish(JSON.stringify({ decision: reply.decision, ...(reply.reason ? { reason: String(reply.reason) } : {}) }));
  });
  socket.on("error", (error) => finish(DENY(`the chat's driver is not reachable (${error.code ?? error.message}).`)));
  socket.on("close", () => finish(DENY("the chat's driver closed the connection.")));
});
