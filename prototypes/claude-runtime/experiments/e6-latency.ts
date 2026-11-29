// Experiment 6: latency, SDK session vs today's bridge (Pi rpc + pi-claude-bridge), same tiny prompt,
// Haiku 5.5, thinking off on both. 5 runs each.
//   node experiments/e6-latency.ts sdk-cold | sdk-warm | bridge-cold | bridge-warm
// Cold = process spawn -> ready/init, -> first text token, -> turn end.
// Warm = in one live process: send -> first text token, -> turn end (after one warm-up turn).
import { spawn } from "node:child_process";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { homedir } from "node:os";
import { createInterface } from "node:readline";
import { JsonlLog, LOG_ROOT, WORK_DIR } from "../lib/log.ts";
import { Session } from "../lib/session.ts";

const mode = process.argv[2];
const N = Number(process.argv[3] ?? 5);
const PROMPT = "Reply with exactly: ok";
const log = new JsonlLog(`e6-latency-${mode}`);
const runs: Record<string, number>[] = [];
const isDelta = (m: any) => m.type === "stream_event" && m.event?.type === "content_block_delta" && m.event.delta?.type === "text_delta";
const sdkOpts = { thinking: { type: "disabled" } } as any;

async function sdkTurn(s: Session) {
  const t0 = Date.now();
  const first = s.waitFor(isDelta).then(() => Date.now());
  const r = s.waitResult().then(() => Date.now());
  s.send(PROMPT);
  return { firstToken: (await first) - t0, result: (await r) - t0 };
}

// ---- bridge (Pi rpc) ----
const PI = join(homedir(), ".cypher/pi-runtime/current/bin/pi");
const AGENT_DIR = join(LOG_ROOT, "bridge-agent");
function startPi() {
  const sessionDir = join(LOG_ROOT, "bridge-sessions");
  mkdirSync(sessionDir, { recursive: true });
  const child = spawn(PI, ["--mode", "rpc", "--session-dir", sessionDir, "--model", "claude-bridge/claude-haiku-5-5", "--thinking", "off"], {
    cwd: WORK_DIR,
    env: { ...process.env, PI_CODING_AGENT_DIR: AGENT_DIR },
    stdio: ["pipe", "pipe", "pipe"],
  });
  const listeners: ((e: any) => void)[] = [];
  createInterface({ input: child.stdout! }).on("line", (line) => {
    let e: any;
    try { e = JSON.parse(line); } catch { return; }
    log.write("pi.event", { type: e.type, sub: e.assistantMessageEvent?.type, command: e.command, success: e.success, error: e.error });
    for (const l of [...listeners]) l(e);
  });
  child.stderr!.on("data", (d) => log.write("pi.stderr", { d: d.toString().slice(0, 500) }));
  const waitFor = (pred: (e: any) => boolean, ms = 120_000) =>
    new Promise<number>((res, rej) => {
      const t = setTimeout(() => rej(new Error("timeout")), ms);
      const l = (e: any) => {
        if (pred(e)) { clearTimeout(t); listeners.splice(listeners.indexOf(l), 1); res(Date.now()); }
      };
      listeners.push(l);
    });
  const send = (cmd: object) => child.stdin!.write(JSON.stringify(cmd) + "\n");
  return { child, waitFor, send };
}
const piDelta = (e: any) => e.type === "message_update" && e.assistantMessageEvent?.type === "text_delta";
const piEnd = (e: any) => e.type === "agent_end";
async function piTurn(p: ReturnType<typeof startPi>) {
  const t0 = Date.now();
  const first = p.waitFor(piDelta);
  const end = p.waitFor(piEnd);
  p.send({ type: "prompt", message: PROMPT });
  return { firstToken: (await first) - t0, result: (await end) - t0 };
}

if (mode === "sdk-cold") {
  for (let i = 0; i < N; i++) {
    const t0 = Date.now();
    const s = new Session({ log, options: sdkOpts });
    const init = s.waitFor((m) => m.type === "system" && (m as any).subtype === "init").then(() => Date.now() - t0);
    const t = await sdkTurn(s);
    runs.push({ init: await init, firstToken: t.firstToken, result: t.result });
    s.close();
    await s.done;
  }
} else if (mode === "sdk-warm") {
  const s = new Session({ log, options: sdkOpts });
  await sdkTurn(s); // warm-up
  for (let i = 0; i < N; i++) runs.push(await sdkTurn(s));
  s.close();
  await s.done;
} else if (mode === "bridge-cold") {
  for (let i = 0; i < N; i++) {
    const t0 = Date.now();
    const p = startPi();
    const ready = p.waitFor((e) => e.type === "response" && e.command === "get_state", 60_000);
    p.send({ id: "s", type: "get_state" });
    const readyMs = (await ready) - t0;
    const t = await piTurn(p);
    runs.push({ init: readyMs, firstToken: t.firstToken + readyMs, result: t.result + readyMs });
    p.child.kill("SIGTERM");
    await new Promise((r) => p.child.once("exit", r));
  }
} else if (mode === "bridge-warm") {
  const p = startPi();
  await piTurn(p);
  for (let i = 0; i < N; i++) runs.push(await piTurn(p));
  p.child.kill("SIGTERM");
} else {
  console.error("mode?");
  process.exit(2);
}

const stats = (k: string) => {
  const v = runs.map((r) => r[k]).filter((x) => x !== undefined).sort((a, b) => a - b);
  return v.length ? { median: v[Math.floor(v.length / 2)], min: v[0], max: v.at(-1), all: v } : undefined;
};
const summary = { mode, runs, init: stats("init"), firstToken: stats("firstToken"), result: stats("result") };
log.write("summary", summary);
console.log(JSON.stringify(summary));
