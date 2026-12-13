// The staged agy driver runs Cypher's bash over its MCP server with permission control ON (the
// owner's settings shape, every approval `ask`, no judge model): a plain in-project command must
// run and return, not wait. Live check agy-round-4 (docs/development/agy-round-4.md) saw
// `mcp_cypher_bash` hang with no card and no process.
//
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test pi-runtime/agy-driver/bash.staged.test.mjs
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, cpSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, test } from "node:test";
import { fileURLToPath } from "node:url";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");
const here = dirname(fileURLToPath(import.meta.url));
const scratch = realpathSync(mkdtempSync(join(tmpdir(), "agy-bash-staged-")));
after(() => rmSync(scratch, { recursive: true, force: true }));
const agy = join(scratch, "agy");
writeFileSync(agy, `#!/bin/sh\nFAKE_AGY_PLUGIN='${join(stage, "agy-plugin")}' exec '${process.execPath}' '${join(here, "fake-agy.mjs")}' "$@"\n`);
chmodSync(agy, 0o755);
const plugins = join(scratch, "plugins");
mkdirSync(join(plugins, "cypher-antigravity"), { recursive: true });
cpSync(join(stage, "agy-plugin", "plugin.json"), join(plugins, "cypher-antigravity", "plugin.json"));
const agentDir = join(scratch, "agent");
mkdirSync(agentDir, { recursive: true });
const project = join(scratch, "project");
mkdirSync(project);
writeFileSync(join(project, "calc.py"), "print(1)\n");
// The live instance's permissions.json (SetPiPermissionSettings with every approval `ask`).
const SETTINGS = {
  version: 1,
  enabled: true,
  approval: { "external.write": "ask", "protected.write": "ask", "sensitive.read": "ask", "sensitive.write": "ask", network: "ask", tools: "ask", escalate: "ask" },
  judge: { model: null },
  tools: { mcp: "allow", overrides: {} },
  sensitive: { add: [], remove: [] },
  protected: { add: [], remove: [] },
  writableSupport: { add: [], remove: [] },
  network: { localBinding: true, unixSockets: [], mode: "open", allowDomains: { add: [], remove: [] } },
  rules: [],
  commands: [],
  rulesVersion: 2,
};
writeFileSync(join(agentDir, "permissions.json"), `${JSON.stringify(SETTINGS)}\n`);
const children = new Set();
after(() => {
  for (const child of children) if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
});

function driver(extra = {}) {
  const env = { ...process.env, CYPHER_AGY_PLUGINS_DIR: plugins, PI_CODING_AGENT_DIR: agentDir };
  for (const key of Object.keys(env)) if (key.startsWith("CYPHER_") && !["CYPHER_AGY_PLUGINS_DIR"].includes(key)) delete env[key];
  Object.assign(env, extra);
  const child = spawn(join(stage, "bin", "node"), [join(stage, "agy-driver", "main.mjs")], { env, cwd: scratch, stdio: ["pipe", "pipe", "pipe"] });
  children.add(child);
  const lines = [];
  const errors = [];
  let buffer = "";
  const waiters = new Set();
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk) => errors.push(chunk));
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
      const timer = setTimeout(() => {
        waiters.delete(check);
        reject(new Error(`timed out waiting for ${label}:\nframes ${JSON.stringify(lines).slice(-2500)}\nstderr ${errors.join("").slice(-2500)}`));
      }, ms);
      waiters.add(check);
      check();
    });
  const send = (frame) => child.stdin.write(`${JSON.stringify(frame)}\n`);
  return { child, lines, errors, until, send };
}

// As the engine starts a project chat (live agy-round4: a chat id, its level file and env, the owner's words).
const ENGINE_ENV = {
  CYPHER_CHAT_ID: "agy-r4-chat",
  CYPHER_PERMISSION_LEVEL: "workspace-write",
  CYPHER_OWNER_WORDS: JSON.stringify({ messages: [{ text: "Run ls -la in this project with your bash tool." }] }),
  CYPHER_MEMORY: "1",
};
mkdirSync(join(agentDir, "cypher-permissions", "levels"), { recursive: true });
writeFileSync(join(agentDir, "cypher-permissions", "levels", "agy-r4-chat.json"), JSON.stringify({ level: "workspace-write", at: Date.now() }));

for (const role of ["chat", "child", "engine-env"]) {
  test(`staged agy driver: Cypher's bash over MCP runs a plain in-project command (${role})`, { timeout: 90_000 }, async () => {
    const d = driver(role === "engine-env" ? ENGINE_ENV : {});
    await d.until((line) => line.type === "ready", "ready");
    const config = { cwd: project, model: "gemini-4-hydrogen", reasoning: "low", sandbox: "workspace-write", agyPath: agy };
    if (role === "child") config.tools = ["read", "grep", "find", "ls", "bash"];
    d.send({ type: "start", config });
    await d.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
    d.send({ type: "send", uuid: "u1", text: `mcp bash {"command":"ls -la"}\nsay ok` });
    const done = await d.until((line) => line.event?.type === "done", "done", 60_000);
    const result = d.lines.find((line) => line.event?.type === "toolResult");
    assert.ok(result, `the bash call has a result; frames ${JSON.stringify(d.lines).slice(-1500)}`);
    assert.match(JSON.stringify(result), /calc\.py/, "ls listed the project");
    assert.equal(done.event.status, "completed");
    d.send({ type: "close" });
  });
}

// Round 5 item 2 (owner, 2026-12-12): a read-only profile's child (the engine passes
// CYPHER_SUBAGENT_ACCESS=read-only) keeps bash, in a read-only sandbox: a read runs, a write to a
// project file is refused by the sandbox (the file is unchanged), a write in temp runs, and nobody
// is asked. Real Landstrip, as the live app runs it.
test("staged agy driver: a read-only child's bash reads the project and writes temp, but cannot write the project", { timeout: 120_000 }, async () => {
  const d = driver({ ...ENGINE_ENV, CYPHER_CHAT_ID: "agy-r5-child", CYPHER_SUBAGENT_ACCESS: "read-only", PI_SUBAGENT_ROLE: "child", PI_SUBAGENT_AGENT: "reviewer" });
  await d.until((line) => line.type === "ready", "ready");
  d.send({ type: "start", config: { cwd: project, model: "gemini-4-hydrogen", reasoning: "low", sandbox: "workspace-write", agyPath: agy, tools: ["read", "grep", "find", "ls", "bash"] } });
  await d.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  const tmpFile = join(tmpdir(), `agy-r5-ro-${process.pid}.txt`);
  d.send({ type: "send", uuid: "u1", text: [`mcp bash {"command":"cat calc.py"}`, `mcp bash {"command":"echo changed > calc.py"}`, `mcp bash {"command":"echo ok > ${tmpFile} && cat ${tmpFile}"}`, "say done"].join("\n") });
  const done = await d.until((line) => line.event?.type === "done", "done", 90_000);
  assert.equal(done.event.status, "completed");
  const results = d.lines.filter((line) => line.event?.type === "toolResult").map((line) => line.event);
  assert.equal(results.length, 3, JSON.stringify(results).slice(-1500));
  assert.match(results[0].output, /print\(1\)/, "the read ran");
  assert.match(results[1].output, /Operation not permitted|Permission denied|Read-only|not permitted/i, `the write was refused: ${JSON.stringify(results[1])} file=${JSON.stringify((await import("node:fs")).readFileSync(join(project, "calc.py"), "utf8"))}`);
  assert.match(results[2].output, /ok/, `temp stays writable: ${results[2].output}`);
  assert.equal((await import("node:fs")).readFileSync(join(project, "calc.py"), "utf8"), "print(1)\n", "the project file is unchanged");
  assert.ok(!d.lines.some((line) => line.type === "policyAsk"), "nobody was asked");
  rmSync(tmpFile, { force: true });
  d.send({ type: "close" });
});
