// The staged agy driver, from the bundle alone: `node <stage>/agy-driver/main.mjs` answers `ready`,
// a short-lived `listModels` against a fake `agy` on the path (fake-agy.mjs behind a shell
// wrapper, as the owner's install is a binary), and a chat's start + one turn with the real
// permission library, Cypher's tools over the MCP bridge and the bundled plugin's gate.
//
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test pi-runtime/agy-driver/driver.staged.test.mjs
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, test } from "node:test";
import { fileURLToPath } from "node:url";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");
const here = dirname(fileURLToPath(import.meta.url));
const scratch = mkdtempSync(join(tmpdir(), "agy-staged-"));
after(() => rmSync(scratch, { recursive: true, force: true }));
const agy = join(scratch, "agy");
writeFileSync(agy, `#!/bin/sh\nFAKE_AGY_PLUGIN='${join(stage, "agy-plugin")}' exec '${process.execPath}' '${join(here, "fake-agy.mjs")}' "$@"\n`);
chmodSync(agy, 0o755);
const plugins = join(scratch, "plugins");
mkdirSync(join(plugins, "cypher-antigravity"), { recursive: true });
cpSync(join(stage, "agy-plugin", "plugin.json"), join(plugins, "cypher-antigravity", "plugin.json"));
// A fresh device's agent dir: no permissions.json, so permission control is on by default
// (protocol/vectors/permission-control-v1.json) and an agy chat starts without touching settings.
const agentDir = join(scratch, "agent");
mkdirSync(agentDir, { recursive: true });
// The owner turned permission control off: the driver refuses an agy chat its policy can't enforce.
const offAgentDir = join(scratch, "agent-off");
mkdirSync(offAgentDir, { recursive: true });
writeFileSync(join(offAgentDir, "permissions.json"), `${JSON.stringify({ version: 1, enabled: false })}\n`);
// Every driver this file starts is killed when the file ends, passed or not: a failed wait never
// leaves a live child holding the event loop open.
const children = new Set();
after(() => {
  for (const child of children) if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
});
/** Per test: a failure ends the test instead of hanging the file. */
const BOUNDED = { timeout: 90_000 };

function driver(dir = agentDir) {
  const env = { ...process.env, CYPHER_AGY_PLUGINS_DIR: plugins, PI_CODING_AGENT_DIR: dir };
  for (const key of Object.keys(env)) if (key.startsWith("CYPHER_") && !["CYPHER_AGY_PLUGINS_DIR"].includes(key)) delete env[key];
  const child = spawn(join(stage, "bin", "node"), [join(stage, "agy-driver", "main.mjs")], { env, cwd: scratch, stdio: ["pipe", "pipe", "inherit"] });
  children.add(child);
  const lines = [];
  let buffer = "";
  const waiters = new Set();
  child.stdout.setEncoding("utf8");
  child.stdout.on("data", (chunk) => {
    buffer += chunk;
    let at;
    while ((at = buffer.indexOf("\n")) >= 0) {
      lines.push(JSON.parse(buffer.slice(0, at)));
      buffer = buffer.slice(at + 1);
      for (const waiter of waiters) waiter();
    }
  });
  const until = (predicate, label, ms = 20_000) =>
    new Promise((resolve, reject) => {
      const check = () => {
        const found = lines.find(predicate);
        if (!found) return;
        waiters.delete(check);
        clearTimeout(timer);
        resolve(found);
      };
      const timer = setTimeout(() => reject(new Error(`timed out waiting for ${label}: ${JSON.stringify(lines).slice(-1200)}`)), ms);
      waiters.add(check);
      check();
    });
  const send = (frame) => child.stdin.write(`${JSON.stringify(frame)}\n`);
  const exited = new Promise((resolve) => child.on("exit", resolve));
  return { child, lines, until, send, exited };
}

test("staged agy driver: ready, then listModels against agy on the path, and it exits", BOUNDED, async () => {
  const d = driver();
  const ready = await d.until((line) => line.type === "ready", "ready");
  assert.deepEqual(ready, { type: "ready", wire: { major: 1, minor: 1 }, driver: "0.1.0", runtime: "agy" });
  d.send({ type: "listModels", cwd: scratch, agyPath: agy });
  const models = await d.until((line) => line.type === "agyModels", "agyModels");
  assert.equal(models.models[0].id, "gemini-4-hydrogen");
  await d.exited;
});

test("staged agy driver: on a fresh agent dir (no permissions.json), a chat turn with the real policy, a read through the bundled gate, Cypher's tools over MCP", BOUNDED, async () => {
  const d = driver();
  await d.until((line) => line.type === "ready", "ready");
  d.send({ type: "start", config: { cwd: scratch, model: "gemini-4-hydrogen", reasoning: "low", sandbox: "workspace-write", agyPath: agy } });
  await d.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  d.send({ type: "send", uuid: "u1", text: `tool read_file {"Path":"${join(scratch, "a.txt")}"}\nsay ok` });
  const done = await d.until((line) => line.event?.type === "done", "done", 60_000);
  assert.equal(done.event.status, "completed");
  const result = d.lines.find((line) => line.event?.type === "toolResult");
  assert.ok(result, "the read has a result");
  assert.ok(!d.lines.some((line) => line.event?.type === "error"), "no refusal");
  d.send({ type: "close" });
  await d.exited;
});

test("staged agy driver: with permission control turned off (`enabled: false`) the chat is refused at start", BOUNDED, async () => {
  const d = driver(offAgentDir);
  await d.until((line) => line.type === "ready", "ready");
  d.send({ type: "start", config: { cwd: scratch, model: "gemini-4-hydrogen", reasoning: "low", sandbox: "workspace-write", agyPath: agy } });
  const done = await d.until((line) => line.event?.type === "done", "done");
  assert.equal(done.event.status, "errored");
  assert.match(done.event.error, /permission control/);
  assert.ok(!d.lines.some((line) => line.event?.type === "sessionStarted"), "agy never started");
  d.send({ type: "close" });
  await d.exited;
});
