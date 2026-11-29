// Experiment 1E: kill -9 the driver and the Claude Code child mid-tool, then resume by session id
// from a fresh process.
//   node experiments/e1-kill.ts start    — turn 1 (a fact), turn 2 starts a 60 s exec; SIGKILL everything 3 s in
//   node experiments/e1-kill.ts resume   — fresh process: inspect the transcript, resume, ask about turn 1 and 2
import { execSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { getSessionMessages } from "@anthropic-ai/claude-agent-sdk";
import { JsonlLog, LOG_ROOT, WORK_DIR } from "../lib/log.ts";
import { side } from "../lib/cypher-mcp.ts";
import { Session, assistantText } from "../lib/session.ts";

const phase = process.argv[2];
const stateFile = join(LOG_ROOT, "e1-kill.state.json");
const log = new JsonlLog(`e1-kill-${phase}`);

if (phase === "start") {
  const s = new Session({ log });
  await s.turn("Remember: the secret word is PINEAPPLE. Reply OK.");
  side.on("event", (e: any) => {
    if (e.tool !== "exec" || e.type !== "start") return;
    setTimeout(() => {
      const children = execSync(`pgrep -P ${process.pid} || true`).toString().trim().split("\n").filter(Boolean);
      const state = { sessionId: s.sessionId, driverPid: process.pid, children, killedAt: Date.now() };
      writeFileSync(stateFile, JSON.stringify(state));
      log.write("kill", state);
      for (const c of children) {
        try { process.kill(Number(c), "SIGKILL"); } catch {}
      }
      process.kill(process.pid, "SIGKILL");
    }, 3000);
  });
  s.send("Call mcp__cypher__exec once with command: sleep 60; echo done-sleeping\nThen reply with its output.");
  await new Promise(() => {});
} else {
  const state = JSON.parse(readFileSync(stateFile, "utf8"));
  log.write("state", state);
  const before = await getSessionMessages(state.sessionId, { dir: WORK_DIR });
  log.write("transcript_before_resume", before.map((m: any) => ({ type: m.type, uuid: m.uuid, content: JSON.stringify(m.message?.content ?? "").slice(0, 160) })));
  const t0 = Date.now();
  const s = new Session({ log, options: { resume: state.sessionId } });
  const from = s.messages.length;
  const { result } = await s.turn("What is the secret word? And did your last exec command finish, and what was it? Answer in one short line.");
  log.note("resumed answer", { text: assistantText(s, from), subtype: result.subtype, sameSession: s.sessionId === state.sessionId, newSessionId: s.sessionId, ms: Date.now() - t0 });
  const after = await getSessionMessages(s.sessionId!, { dir: WORK_DIR });
  log.write("transcript_after_resume", after.map((m: any) => ({ type: m.type, uuid: m.uuid, content: JSON.stringify(m.message?.content ?? "").slice(0, 160) })));
  s.close();
  await s.done;
  console.log(log.path);
}
