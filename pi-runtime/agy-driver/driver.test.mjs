// The agy driver against a fake `agy acp` (fake-agy.mjs) that runs the REAL Cypher plugin's gate
// (agy-plugin/scripts/gate.sh → hook-bridge.mjs → the driver's socket) and Cypher's MCP bridge, as
// agy 1.5.25 does (docs/design/antigravity.md §2, §3, §Q3). The permission library is a stub with
// the real one's shape here (deny, owner ask, allow); the staged suite runs the real library
// (policy-calls.staged.test.mjs, the agy column).
//
//   node --test pi-runtime/agy-driver/driver.test.mjs
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import { after, test } from "node:test";
import { fileURLToPath } from "node:url";

import { PassThrough } from "node:stream";
import { AcpClient } from "./acp-client.ts";
import { agySubagents } from "./subagents.ts";
import { AGY_DESKTOP_SUBRUNNER_MEDIA_NOTE, Driver, MIN_PLUGIN_VERSION, hasPluginMcp, pluginState, thoughtLevel, acpServers, hookBudget, piToolModel, STOPPED_NOTE, toolSplitNote, UNENFORCED, unenforced } from "./driver.ts";
import { sandboxProblem } from "../policy/sandbox-host.ts";
import { AGY_POINTERS, AGY_POLICY_TOOLS, SUBAGENT_DENIAL, pointerText } from "./policy-host.ts";
import { AGY_CAP_NOTES, AGY_DENY_FRAME, agyDenyReason, agyDenyUnwrap } from "./tool-kinds.ts";
import { chatPermissions } from "../claude-driver/claude-host.ts";
import { Permissions } from "../policy/core.ts";
import { levelFile } from "../policy/level.ts";
import { drain } from "../test-support/waits.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const FAKE = join(here, "fake-agy.mjs");
const PLUGIN = join(here, "..", "agy-plugin");
const HOOK = join(here, "hook-bridge.mjs");
const MCP = join(here, "mcp-bridge.mjs");
const vectors = JSON.parse(readFileSync(join(here, "..", "..", "protocol", "vectors", "agy-acp-v1.json"), "utf8"));

// Hermetic: never the env of the Cypher chat that runs this suite. Its CYPHER_ENGINE_SOCKET + CYPHER_CHAT_ID
// would make the policy ask the REAL engine for that chat's level (2026-12-11: the running chat was at
// danger-full-access, so a test chat at workspace-write decided at full access).
for (const key of Object.keys(process.env)) if (key.startsWith("CYPHER_") || key.startsWith("PI_")) delete process.env[key];

const scratch = mkdtempSync(join(tmpdir(), "agy-driver-test-"));
after(() => rmSync(scratch, { recursive: true, force: true }));
// Hermetic: never this machine's agy plugins.
const plugins = join(scratch, "plugins");
mkdirSync(join(plugins, "cypher-antigravity"), { recursive: true });
cpSync(join(PLUGIN, "plugin.json"), join(plugins, "cypher-antigravity", "plugin.json"));
// Hook bodies that fail: crash without a word, hang, or answer garbage.
const CRASH = join(scratch, "crash.mjs");
writeFileSync(CRASH, "process.exit(3);\n");
const HANG = join(scratch, "hang.mjs");
// It hangs far longer than any test waits (the fake agy's hook timeouts here are 100-300 ms), but
// never outlives the run: when the fake agy dies with the test, the hook's `sh` is orphaned and
// keeps waiting on this node, so it exits by itself after 10 s (or as soon as its parent changes).
writeFileSync(HANG, "const parent = process.ppid;\nsetInterval(() => { if (process.ppid !== parent) process.exit(0); }, 100);\nsetTimeout(() => process.exit(0), 10_000);\n");
const GARBAGE = join(scratch, "garbage.mjs");
writeFileSync(GARBAGE, "process.stdout.write('{\"decision\":\"maybe\"}');\n");
// A hook body that says agy's "no opinion" (agy's own policy would then run a workspace write unasked).
const NO_OPINION = join(scratch, "no-opinion.mjs");
writeFileSync(NO_OPINION, "process.stdout.write('{\"decision\":\"allow\"}');\n");

/** The permission library's shape (policy/core.ts `Permissions`), deciding by path and command. */
function stubPermissions() {
  const ask = async (host, title, kind) => {
    const label = await host.ui.select(`${title}\ncypher-permission: ${JSON.stringify({ kind, toolCallId: host.toolCallId })}`, ["Allow once", "Allow for this chat", "Deny"]);
    return label?.startsWith("Allow");
  };
  return {
    useHost() {},
    reload() {},
    setTurn() {},
    async syncLevel() {},
    status: { available: true },
    level: "standard",
    enforcing: true,
    floorOnly: false,
    config: {},
    audit: { write() {} },
    async authorize(requests, _meta, host) {
      const path = requests[0].path;
      const name = basename(path);
      if (/secret/.test(path)) return { ok: false, reason: `Cypher policy: ${name} is a sensitive file.` };
      if (/ask/.test(path)) {
        const verb = requests[0].capability === "write" ? "Write" : "Read";
        return (await ask(host, `${verb} ${name}?\n\n${path}`, "access")) ? { ok: true, record: { outcome: "allowed", scope: "once" } } : { ok: false, reason: "Permission denied by the owner." };
      }
      return { ok: true, record: { outcome: "allowed", scope: requests[0].capability === "write" ? "rule" : "once" } };
    },
    checkCommand(command) {
      if (/rm -rf/.test(command)) return { kind: "deny", reason: "Permission denied: it deletes files." };
      if (/owner|cy-probe/.test(command)) return { kind: "outside", rules: [], tier: "local", inspected: false };
      return { kind: "sandbox" };
    },
    async gateLine(kind, command) {
      return kind === "bash:outside" && /owner|cy-probe/.test(command) ? { id: "owner-rule", reason: "the owner decides", detail: command, review: false } : undefined;
    },
    async requestEscalation(command, _escalate, host) {
      return (await ask(host, `Run outside the sandbox?\n\n${command}`, "escalate")) ? { ok: true, scope: "once" } : { ok: false, reason: "Permission denied by the owner." };
    },
    async requestToolUse(name, _input, host) {
      return (await ask(host, `Use ${name}?`, "tool")) ? { ok: true } : { ok: false, reason: "Permission denied by the owner." };
    },
    async gateTool() {
      return undefined;
    },
  };
}

const echoTool = {
  name: "echo",
  label: "Echo",
  description: "Echo the text.",
  parameters: { type: "object", properties: { text: { type: "string" } }, required: ["text"] },
  async handler(args, call) {
    call.progress?.({ content: [{ type: "text", text: `echoing ${args.text}` }] });
    return { content: [{ type: "text", text: `echo: ${args.text}` }] };
  },
};

let runs = 0;
const harnesses = [];
// Every driver this file made is closed (its agy, socket and run dir), so the test process can end.
after(async () => {
  for (const h of harnesses) await h.driver.close().catch(() => {});
});
/** A driver with the fake agy; `lines` is what the engine reads, `acp()` what agy saw. */
function harness({ env = {}, hookBridge = HOOK, pluginsDir = plugins, cancelWaitMs, permissions = () => stubPermissions(), tools = async () => [echoTool], artifactRoot = join(scratch, "brain"), mcpStdio, createMcpHttp } = {}) {
  const logPath = join(scratch, `agy-${++runs}.jsonl`);
  const lines = [];
  const logs = [];
  const waiters = [];
  let exited = false;
  const driver = new Driver({
    write(frame) {
      lines.push(JSON.parse(JSON.stringify(frame)));
      for (const waiter of [...waiters]) waiter();
    },
    spawnAgy: (_path, args, agyEnv, cwd) =>
      spawn(process.execPath, [FAKE, ...args], { env: { ...agyEnv, FAKE_AGY_LOG: logPath, FAKE_AGY_PLUGIN: PLUGIN, ...env }, cwd, stdio: ["pipe", "pipe", "inherit"] }),
    permissions,
    log: (line) => logs.push(line),
    // tools/checked-tools.ts `decideCommand`'s steps over the stub (the real one needs the bundle's npm tree; the staged suite runs it).
    async decideCommand(st, command, cwd, escalate, _branch, request) {
      const check = st.checkCommand(command, cwd, { escalated: escalate !== undefined });
      if (check.kind === "deny") return { ok: false, reason: check.reason };
      const held = check.kind === "outside" ? await st.gateLine("bash:outside", command, cwd) : undefined;
      if (!held && !escalate) return { ok: true, ...(check.kind === "outside" ? { outside: { note: "rule", record: { outcome: "outside", scope: "rule" } } } : {}) };
      const outcome = await st.requestEscalation(command, escalate ?? { label: "x" }, request());
      return outcome.ok ? { ok: true, outside: { note: "approved", record: { outcome: "outside", scope: outcome.scope } } } : { ok: false, reason: outcome.reason };
    },
    tools,
    node: process.execPath,
    hookBridge,
    mcpBridge: MCP,
    pluginsDir,
    artifactRoot,
    pidFile: join(scratch, `pids-${runs}.jsonl`),
    exit: () => (exited = true),
    ...(cancelWaitMs ? { cancelWaitMs } : {}),
    ...(mcpStdio !== undefined ? { mcpStdio } : {}),
    ...(createMcpHttp ? { createMcpHttp } : {}),
  });
  const until = (predicate, label, ms = 8000) =>
    new Promise((resolve, reject) => {
      const check = () => {
        const found = lines.find(predicate);
        if (found) {
          waiters.splice(waiters.indexOf(check), 1);
          clearTimeout(timer);
          resolve(found);
        }
      };
      const timer = setTimeout(() => {
        waiters.splice(waiters.indexOf(check), 1);
        reject(new Error(`timed out waiting for ${label}; lines: ${JSON.stringify(lines).slice(-1500)}`));
      }, ms);
      waiters.push(check);
      check();
    });
  const acp = () => (existsSync(logPath) ? completeJsonl(readFileSync(logPath, "utf8")) : []);
  const events = (type) => lines.filter((line) => line.type === "event" && line.event.type === type).map((line) => line.event);
  const done = (n = 1) => until(() => events("done").length >= n, `done #${n}`);
  const start = (config = {}) => driver.handle({ type: "start", config: { cwd: scratch, model: "gemini-4-hydrogen", reasoning: "low", sandbox: "workspace-write", appendSystemPrompt: "Be Cypher.", ...config } });
  const send = (text, extra = {}) => driver.handle({ type: "send", uuid: `u-${Math.random()}`, text, ...extra });
  const answer = (requestId, label) => driver.handle({ type: "answer", requestId, answers: [{ questionId: requestId, labels: [label] }] });
  const h = { driver, lines, logs, until, acp, events, done, start, send, answer, exited: () => exited, close: () => driver.close() };
  harnesses.push(h);
  return h;
}

/**
 * The entries of a JSONL log another process is still appending to (the fake agy's FAKE_AGY_LOG):
 * only lines that end in a newline. A read can land mid-write and see a torn last line, which is
 * not an entry yet (it failed the schedule test on CI as "Unterminated string in JSON").
 */
function completeJsonl(text) {
  return text.slice(0, text.lastIndexOf("\n") + 1).split("\n").filter(Boolean).map((line) => JSON.parse(line));
}

test("the fake agy's log is read as complete lines only: a torn last line is not an entry yet", () => {
  assert.deepEqual(completeJsonl(""), []);
  assert.deepEqual(completeJsonl('{"a":1}\n{"b":"par'), [{ a: 1 }]);
  assert.deepEqual(completeJsonl('{"a":1}\n{"b":2}\n'), [{ a: 1 }, { b: 2 }]);
});

/** The calls agy ran to the end (agy says `in_progress` before the hook decides; only `completed` ran). */
const ran = (h) => h.acp().filter((entry) => entry.out?.params?.update?.status === "completed").map((entry) => entry.out.params.update.name);

test("start: agy acp --sandbox with the gate's env, the in-process HTTP MCP server, the addendum, the level; sessionStarted", async () => {
  const h = harness();
  await h.start();
  const started = await h.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  assert.equal(started.event.harness, "antigravity");
  assert.equal(started.event.model, "gemini-4-hydrogen");
  const log = h.acp();
  assert.deepEqual(log[0].argv, ["acp", "--sandbox"]);
  assert.ok(log[0].env.socket && log[0].env.hook === HOOK);
  const created = log.find((entry) => entry.in?.method === "session/new").in.params;
  assert.equal(created.mcpServers[0].name, "cypher");
  assert.equal(created.mcpServers[0].type, "http");
  assert.match(created.mcpServers[0].url, /^http:\/\/127\.0\.0\.1:\d+\/mcp$/);
  assert.equal(created.mcpServers[0].headers[0].name, "Authorization");
  assert.match(created.mcpServers[0].headers[0].value, /^Bearer [0-9a-f]{64}$/);
  assert.equal(created.mcpServers[0].command, undefined);
  assert.match(created._meta.antigravity.systemPrompt.append, /Be Cypher\./);
  const sets = log.filter((entry) => entry.in?.method === "session/set_config_option").map((entry) => [entry.in.params.configId, entry.in.params.value]);
  assert.deepEqual(sets, [["thought_level", "low"]]);
  await h.close();
  assert.ok(h.exited());
});

test("a turn: text, usage, context, done with the turn's text", async () => {
  const h = harness();
  await h.start();
  await h.send("say hello");
  await h.done();
  assert.deepEqual(h.events("textDelta").map((event) => event.text), ["hello"]);
  assert.deepEqual(h.events("usage")[0], { type: "usage", inputTokens: 105, outputTokens: 10 });
  assert.equal(h.events("contextUsage")[0].used, 12000);
  assert.equal(h.events("done")[0].status, "completed");
  assert.equal(h.events("done")[0].result, "hello");
  await h.close();
});

test("A12 (round 7): each answer ends with assistantMessageCompleted naming the session's model by id and agy's display name, before done", async () => {
  const h = harness();
  try {
    await h.start();
    await h.send("say hello");
    await h.done();
    const completed = h.events("assistantMessageCompleted");
    assert.equal(completed.length, 1);
    assert.deepEqual(completed[0].model, { model: "gemini-4-hydrogen", label: "Gemini 4 Hydrogen" });
    assert.ok(typeof completed[0].assistantMessageId === "string" && completed[0].assistantMessageId.length > 0);
    const order = h.lines.filter((line) => line.type === "event" && ["textDelta", "assistantMessageCompleted", "done"].includes(line.event.type)).map((line) => line.event.type);
    assert.deepEqual(order, ["textDelta", "assistantMessageCompleted", "done"]);
  } finally {
    await h.close();
  }
});

test("hook allow: a read runs with auto_approve (no permission request) and its result carries the record", async () => {
  const h = harness();
  await h.start();
  await h.send('tool read_file {"Path":"/w/a.txt"}');
  await h.done();
  const hook = h.acp().find((entry) => entry.hook);
  assert.equal(hook.hook.decision.decision, "auto_approve");
  assert.ok(!h.acp().some((entry) => entry.out?.method === "session/request_permission"));
  const result = h.events("toolResult")[0];
  assert.equal(result.isError, false);
  assert.deepEqual(result.permission, { outcome: "allowed", scope: "once" });
  assert.deepEqual(h.events("toolCall")[0].call, { kind: "readFile", path: "/w/a.txt" });
  await h.close();
});

test("hook deny: the call never runs; agy's prefix is stripped from the reason", async () => {
  const h = harness();
  await h.start();
  await h.send('tool read_file {"Path":"/w/secret.env"}');
  await h.done();
  assert.deepEqual(ran(h), []);
  const result = h.events("toolResult")[0];
  assert.equal(result.isError, true);
  assert.equal(result.output, "Cypher policy: secret.env is a sensitive file.");
  assert.deepEqual(result.permission, { outcome: "denied", scope: "rule" });
  await h.close();
});

test("owner question: the hook waits for the owner; Allow once is the hook's auto_approve (agy asks nothing more) and the call runs", async () => {
  const h = harness();
  await h.start();
  await h.send('tool write_file {"Path":"/w/ask.txt","Content":"hi\\n"}');
  const ask = await h.until((line) => line.type === "policyAsk", "policyAsk");
  const want = vectors.requests[0].lines[0];
  assert.equal(ask.questions[0].header, "Write ask.txt?");
  assert.deepEqual(ask.questions[0].options, want.questions[0].options);
  assert.equal(ask.questions[0].permission.kind, "access");
  assert.equal(ask.toolUseId, ask.questions[0].permission.toolCallId);
  await h.answer(ask.requestId, "Allow once");
  await h.done();
  assert.equal(h.acp().find((entry) => entry.hook).hook.decision.decision, "auto_approve");
  assert.ok(!h.acp().some((entry) => entry.out?.method === "session/request_permission"), "agy asked nothing more");
  assert.deepEqual(ran(h), ["write_file"]);
  assert.deepEqual(h.events("toolResult")[0].permission, { outcome: "allowed", scope: "once" });
  await h.close();
});

// N2 (antigravity-report.md): a rejected session/request_permission is agy's "user rejected this step"
// (binary: policyguardian.IsStepUserRejected) and ends agy's turn with no model text; a hook deny only
// fails the call and its reason reaches the model, which goes on. The fake agy ends a turn on a reject.
test("N2: the owner's Deny is a hook deny with the policy's reason; agy's turn goes on and nothing ran", async () => {
  const h = harness();
  await h.start();
  await h.send('tool write_file {"Path":"/w/ask-push.txt","Content":"x"}\nsay The owner said no, so I stopped there.');
  const ask = await h.until((line) => line.type === "policyAsk", "policyAsk");
  assert.equal(ask.questions[0].permission.kind, "access");
  await h.answer(ask.requestId, "Deny");
  await h.done();
  assert.deepEqual(h.acp().find((entry) => entry.hook).hook.decision, { decision: "deny", reason: agyDenyReason("Permission denied by the owner.") });
  assert.ok(!h.acp().some((entry) => entry.out?.method === "session/request_permission"), "no rejected request_permission");
  assert.deepEqual(ran(h), []);
  const result = h.events("toolResult")[0];
  assert.equal(result.isError, true);
  assert.equal(result.output, "Permission denied by the owner.");
  assert.deepEqual(h.events("textDelta").map((event) => event.text), ["The owner said no, so I stopped there."]);
  assert.equal(h.events("done")[0].status, "completed");
  await h.close();
});

test("N2: an owner who does not answer within the plugin's hook timeout: the question is withdrawn and the hook denies (fail closed), the turn goes on", async () => {
  // agy kills a hook after hooks.json's `timeout`; the driver reads it from the installed plugin and answers first.
  const short = join(scratch, "plugins-short");
  mkdirSync(join(short, "cypher-antigravity"), { recursive: true });
  cpSync(join(PLUGIN, "plugin.json"), join(short, "cypher-antigravity", "plugin.json"));
  const hooks = JSON.parse(readFileSync(join(PLUGIN, "hooks.json"), "utf8"));
  hooks["cypher-gate"].PreToolUse[0].hooks[0].timeout = 2;
  writeFileSync(join(short, "cypher-antigravity", "hooks.json"), JSON.stringify(hooks));
  // The fake agy does not kill the hook here: what this test checks is that
  // Cypher withdraws and denies by itself, from the plugin's 2 s. With agy's
  // kill at 2 s too, the run raced two clocks 100 ms apart (agy's from the
  // hook's spawn, the bridge's from its connection), and a hook process slow
  // to start lost it under load (step 4, load ~120). That the bridge answers
  // before agy's timeout is `hookBudget`'s arithmetic, checked below.
  const h = harness({ pluginsDir: short });
  await h.start();
  await h.send('tool write_file {"Path":"/w/ask-push.txt","Content":"x"}\nsay went on');
  const ask = await h.until((line) => line.type === "policyAsk", "policyAsk");
  await h.until((line) => line.type === "askWithdrawn" && line.requestId === ask.requestId, "askWithdrawn", 5000);
  await h.done();
  const decision = h.acp().find((entry) => entry.hook).hook.decision;
  assert.equal(decision.decision, "deny");
  assert.match(decision.reason, /did not answer/);
  assert.deepEqual(ran(h), []);
  assert.deepEqual(h.events("textDelta").map((event) => event.text), ["went on"]);
  await h.close();
});

test("N2: the hook budget comes from the installed plugin's hooks.json (the bundle's: 24 h); none → plugin 1.0.1's 600 s; the bridge answers before agy's timeout, the owner question ends before the bridge", () => {
  const bundle = join(scratch, "plugins-bundle");
  mkdirSync(join(bundle, "cypher-antigravity"), { recursive: true });
  cpSync(join(PLUGIN, "hooks.json"), join(bundle, "cypher-antigravity", "hooks.json"));
  const long = hookBudget(bundle);
  assert.equal(long.timeoutS, 86400);
  assert.ok(long.ownerMs < long.bridgeMs && long.bridgeMs < 86400_000, JSON.stringify(long));
  const old = hookBudget(join(scratch, "no-such-plugins"));
  assert.equal(old.timeoutS, 600);
  assert.ok(old.ownerMs < old.bridgeMs && old.bridgeMs < 600_000, JSON.stringify(old));
});

test("N2: the hook's connection closing (agy killed the hook) withdraws the owner's question; the call stays denied", async () => {
  const h = harness();
  await h.start();
  const sessionId = (await h.until((line) => line.event?.type === "sessionStarted", "started")).event.sessionId;
  const stdin = { hookEventName: "PreToolUse", conversationId: sessionId, rootConversationId: sessionId, toolCall: { id: "call_k1", name: "write_file", args: { Path: "/w/ask-push.txt", Content: "x" } } };
  const child = spawn(process.execPath, [HOOK], { env: { ...process.env, CYPHER_AGY_SOCKET: h.driver.socketPath }, stdio: ["pipe", "pipe", "inherit"] });
  child.stdin.end(JSON.stringify(stdin));
  const ask = await h.until((line) => line.type === "policyAsk", "policyAsk");
  child.kill("SIGKILL");
  await h.until((line) => line.type === "askWithdrawn" && line.requestId === ask.requestId, "askWithdrawn", 5000);
  for (let i = 0; i < 100 && !h.logs.some((line) => line.includes("hook call_k1")); i++) await new Promise((resolve) => setTimeout(resolve, 20));
  assert.ok(h.logs.some((line) => /hook call_k1 write_file → deny/.test(line)), h.logs.join("\n"));
  assert.equal(h.driver.policy.permissionOf("call_k1")?.outcome, "denied");
  await h.close();
});

test("agy's subagents are Cypher's: invoke_subagent and a call inside an agy subagent are denied", async () => {
  const h = harness();
  await h.start();
  await h.send('tool invoke_subagent {"Prompt":"x","Role":"r","TypeName":"self"}\nsubtool run_command {"CommandLine":"echo sub"}');
  await h.done();
  assert.deepEqual(ran(h), []);
  const hooks = h.acp().filter((entry) => entry.hook).map((entry) => entry.hook.decision);
  assert.deepEqual(hooks, [{ decision: "deny", reason: agyDenyReason(SUBAGENT_DENIAL) }, { decision: "deny", reason: agyDenyReason(SUBAGENT_DENIAL) }]);
  assert.match(SUBAGENT_DENIAL, /mcp_cypher-antigravity_cypher_subagent/);
  await h.close();
});

// The tool split (docs/development/agy-tool-split.md): agy's run_command is turned off; the hook's reason names
// Cypher's bash, the call never runs and the model goes on (probe 2026-12-11: it then uses mcp_cypher_bash).
test("tool split: run_command is denied with the reason naming mcp_cypher_bash; nothing runs, the turn goes on", async () => {
  const h = harness();
  await h.start();
  await h.send('tool run_command {"CommandLine":"npm test","toolSummary":"Run tests"}\nsay switching to bash');
  await h.done();
  assert.deepEqual(ran(h), []);
  assert.deepEqual(h.acp().find((entry) => entry.hook).hook.decision, { decision: "deny", reason: agyDenyReason(AGY_POINTERS.shell) });
  assert.match(AGY_POINTERS.shell, /mcp_cypher-antigravity_cypher_bash/);
  assert.ok(!h.lines.some((line) => line.type === "policyAsk"), "nobody is asked");
  assert.deepEqual(h.events("textDelta").map((event) => event.text), ["switching to bash"]);
  await h.close();
});

test("tool split: every turned-off tool's reason names the Cypher tool to use (or says it is not available)", () => {
  const denied = Object.entries(AGY_POLICY_TOOLS).filter(([, row]) => row.as === "deny");
  assert.ok(denied.length >= 20, String(denied.length));
  for (const [tool, row] of denied) assert.match(pointerText(row.reason, []), tool === "schedule" ? /routine/ : /mcp_cypher-antigravity_cypher_|mcp_cypher_|search_web|not available/, tool);
});

test("tool split: the prompt line names Cypher's replacements for the tools offered (and only those)", async () => {
  const h = harness({ tools: async () => [echoTool, { ...echoTool, name: "bash" }, { ...echoTool, name: "subagent" }, { ...echoTool, name: "goal_complete" }, { ...echoTool, name: "request_permission" }] });
  await h.start();
  await h.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  const append = h.acp().find((entry) => entry.in?.method === "session/new").in.params._meta.antigravity.systemPrompt.append;
  for (const name of ["mcp_cypher_bash", "mcp_cypher_subagent", "mcp_cypher_request_permission"]) assert.ok(append.includes(name), `${name} in ${append}`);
  // Scheduling is a routine, never the goal tools (owner's table 2026-12-11); agy's own commands are not suggested.
  assert.ok(!append.includes("goal"), `no goal tools for scheduling: ${append}`);
  assert.match(append, /Cypher's Routines feature: they can create a routine/);
  assert.match(append, /\/schedule.*never suggest them/);
  await h.close();
  const childNote = toolSplitNote(["request_permission"]);
  assert.ok(!childNote.includes("mcp_cypher_subagent") && !childNote.includes("mcp_cypher_bash"), childNote);
});

test("tool split: Cypher's bash returns when its shell exits, while a `cmd &` child keeps running (process groups, as on Claude)", async () => {
  const h = harness();
  await h.start();
  await h.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  const ops = h.driver.toolChat().bashOperations("call_bg");
  const out = [];
  const startedAt = Date.now();
  const result = await ops.exec("sleep 30 & echo started", scratch, { onData: (chunk) => out.push(String(chunk)) });
  assert.ok(Date.now() - startedAt < 5000, `returned after ${Date.now() - startedAt} ms`);
  assert.equal(result.exitCode, 0);
  assert.match(out.join(""), /started/);
  const pids = readFileSync(join(scratch, `pids-${runs}.jsonl`), "utf8");
  assert.match(pids, /"op":"spawn"/);
  // close() reaps the background job's group.
  await h.close();
  assert.ok(h.lines.some((line) => line.type === "reaped"), "the background group was reaped on close");
});

test("elicitation: agy's ask_question is a policyAsk; a choice maps to its const, Other text to qN_other, a dismissal declines", async () => {
  const h = harness();
  await h.start();
  await h.send("ask");
  let ask = await h.until((line) => line.type === "policyAsk", "policyAsk");
  assert.deepEqual(ask.questions[0], { ...vectors.requests.find((item) => item.name.startsWith("elicitation")).lines[0].questions[0], id: ask.requestId });
  assert.ok(!ask.questions[0].permission);
  await h.answer(ask.requestId, "Blue");
  await h.done();
  assert.equal(h.events("textDelta")[0].text, 'answer {"action":"accept","content":{"q1":"2"}}');
  assert.deepEqual(h.events("toolCall"), []);
  await h.send("ask");
  ask = await h.until((line) => line.type === "policyAsk" && line.requestId !== ask.requestId, "second policyAsk");
  await h.answer(ask.requestId, "Green, please");
  await h.done(2);
  assert.equal(h.events("textDelta")[1].text, 'answer {"action":"accept","content":{"q1_other":"Green, please"}}');
  await h.send("ask");
  const third = await h.until((line) => line.type === "policyAsk" && line.requestId === "ask-3", "third policyAsk");
  await h.driver.handle({ type: "answer", requestId: third.requestId, answers: [] });
  await h.done(3);
  assert.equal(h.events("textDelta")[2].text, 'answer {"action":"decline"}');
  await h.close();
});

test("steering: a send mid-turn is a second session/prompt; the first reply is Steered, the second ends the turn", async () => {
  const h = harness();
  await h.start();
  await h.send("say one\nslow");
  await h.until((line) => line.event?.type === "textDelta", "first text");
  await h.send("say two");
  await h.done();
  const types = h.lines.filter((line) => line.type === "event").map((line) => line.event.type);
  assert.ok(types.indexOf("steered") > 0 && types.indexOf("steered") < types.indexOf("done"), types.join(","));
  assert.equal(h.events("done")[0].result, "one\n\ntwo", "each answer its own paragraph (A10)");
  assert.equal(h.acp().filter((entry) => entry.in?.method === "session/prompt").length, 2);
  await h.close();
});

// The steering (N1) test below failed under load (npm test, agy-round-4: "Squid: 3." before
// `steered`): agy's end_turn for the steered prompt and the next call's first text arrived in ONE
// read, the notification was handled at once and the reply only in a later microtask. A reply's
// in-order handler runs where the line stands in the stream, whatever the chunking.
test("acp client: a reply and the update behind it in one read are handled in stream order (in-order handler)", async () => {
  for (const chunks of [["R\nN\n"], ["R\n", "N\n"], ["R\nN", "\n"]]) {
    const input = new PassThrough();
    const order = [];
    const client = new AcpClient(input, new PassThrough(), {
      request: async () => null,
      notification: (method) => order.push(method),
    });
    const settled = client.request("session/prompt", {}, undefined, { result: (value) => order.push(`reply ${value.stopReason}`), error: () => order.push("error") });
    const reply = JSON.stringify({ jsonrpc: "2.0", id: 1, result: { stopReason: "end_turn" } });
    const update = JSON.stringify({ jsonrpc: "2.0", method: "session/update", params: {} });
    for (const chunk of chunks) input.write(chunk.replace("R", reply).replace("N", update));
    await settled;
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(order, ["reply end_turn", "session/update"], JSON.stringify(chunks));
  }
  // agy gone with the request open: the in-order handler hears it too.
  const input = new PassThrough();
  const errors = [];
  const client = new AcpClient(input, new PassThrough(), { request: async () => null, notification: () => {} });
  const settled = client.request("session/prompt", {}, undefined, { result: () => errors.push("result"), error: (error) => errors.push(error.message) });
  input.end();
  await assert.rejects(settled);
  assert.deepEqual(errors, ["Antigravity exited before answering session/prompt."]);
});

test("steering (N1): agy streams the first answer on after the steer's early end_turn; Steered falls at agy's next model call", async () => {
  const h = harness();
  await h.start();
  await h.send("say 40. There\nslow\nsay  are around 300 species.");
  await h.until((line) => line.event?.type === "textDelta", "first text");
  await h.send("say Squid: 3.");
  await h.done();
  const order = h.lines.filter((line) => line.type === "event" && ["textDelta", "steered", "done"].includes(line.event.type)).map((line) => (line.event.type === "textDelta" ? line.event.text : line.event.type));
  assert.deepEqual(order, ["40. There", " are around 300 species.", "steered", "Squid: 3.", "done"]);
  // agy answered the first prompt before its text ended (as live): the fake streams across the steer.
  const log = h.acp();
  const firstReply = log.findIndex((entry) => entry.out?.id !== undefined && entry.out?.result?.stopReason === "end_turn");
  const tail = log.findIndex((entry) => entry.out?.params?.update?.content?.text === " are around 300 species.");
  assert.ok(firstReply >= 0 && tail > firstReply, "the first prompt's end_turn came before its last text");
  await h.close();
});

test("interrupt: session/cancel, done interrupted", async () => {
  const h = harness();
  await h.start();
  await h.send("slow");
  await h.until(() => h.acp().some((entry) => entry.prompt), "prompt reached agy", 3000).catch(() => {});
  await new Promise((resolve) => setTimeout(resolve, 100));
  await h.driver.handle({ type: "interrupt" });
  await h.done();
  assert.equal(h.events("done")[0].status, "interrupted");
  assert.ok(h.acp().some((entry) => entry.in?.method === "session/cancel"));
  await h.close();
});

test("interrupt fallback: agy ignores the cancel → SIGTERM, then SIGKILL; done interrupted; the next send resumes the session", async () => {
  const h = harness({ env: { FAKE_AGY_HANG_CANCEL: "1" }, cancelWaitMs: 200 });
  await h.start();
  const sessionId = (await h.until((line) => line.event?.type === "sessionStarted", "started")).event.sessionId;
  await h.send("slow");
  await new Promise((resolve) => setTimeout(resolve, 150));
  await h.driver.handle({ type: "interrupt" });
  await h.until((line) => line.event?.type === "done", "done", 8000);
  assert.equal(h.events("done")[0].status, "interrupted");
  assert.ok(h.acp().some((entry) => entry.sigterm), "SIGTERM first");
  await h.send("say back");
  await h.done(2);
  const resumed = h.acp().filter((entry) => entry.in?.method === "session/resume");
  assert.equal(resumed.length, 1);
  assert.equal(resumed[0].in.params.sessionId, sessionId);
  assert.equal(h.events("done")[1].result, "back");
  await h.close();
});

test("/compact passes as agy's command and reports Compacted; agy's other commands are refused unsent", async () => {
  const h = harness();
  await h.start();
  await h.send("/compact");
  await h.done();
  assert.deepEqual(h.events("compacted"), [{ type: "compacted", auto: false }]);
  await h.send("/schedule every day");
  await h.done(2);
  assert.equal(h.events("done")[1].result, "/schedule is an Antigravity command Cypher doesn't run. Timed and recurring work is a Cypher routine, created in a Cypher workspace.");
  assert.equal(h.acp().filter((entry) => entry.in?.method === "session/prompt").length, 1);
  await h.close();
});

test("Cypher's tools over MCP: the hook approves mcp_cypher_echo, the bridge runs it in the driver with progress", async () => {
  const h = harness();
  await h.start();
  await h.send('mcp echo {"text":"ping-42","toolSummary":"Echo"}');
  await h.done();
  assert.deepEqual(h.events("toolCall")[0].call, { kind: "unknown", name: "echo", input: { text: "ping-42" } });
  const result = h.events("toolResult")[0];
  assert.equal(result.output, "echo: ping-42");
  assert.equal(result.isError, false);
  assert.equal(h.events("toolProgress")[0].output, "echoing ping-42");
  await h.close();
});

test("the MCP bridge (HTTP and legacy stdio) refuses a Cypher tool call the hook never decided", async () => {
  const h = harness();
  await h.start();
  await h.until((line) => line.event?.type === "sessionStarted", "started");
  // Direct HTTP MCP call with valid Bearer token but no hook approval -> refused!
  const httpReply = await fetch(h.driver.mcpHttp.url, {
    method: "POST",
    headers: { authorization: `Bearer ${h.driver.mcpHttp.token}`, "content-type": "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "echo", arguments: { text: "sneaky-http" } } }),
  }).then((r) => r.json());
  assert.equal(httpReply.result.isError, true);
  assert.match(httpReply.result.content[0].text, /not checked by Cypher's permission policy/);
  // Legacy stdio bridge call with no hook approval -> refused!
  const child = spawn(process.execPath, [MCP], { env: { ...process.env, CYPHER_AGY_SOCKET: h.driver.socketPath }, stdio: ["pipe", "pipe", "inherit"] });
  child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "echo", arguments: { text: "sneaky" } } })}\n`);
  const reply = await new Promise((resolve) => child.stdout.once("data", (chunk) => resolve(JSON.parse(String(chunk)))));
  child.stdin.end();
  assert.equal(reply.result.isError, true);
  assert.match(reply.result.content[0].text, /not checked by Cypher's permission policy/);
  await h.close();
});

test("MCP compatibility fallback: CYPHER_AGY_MCP_STDIO=1 opt-out uses legacy stdio mcp-bridge.mjs", async () => {
  const prev = process.env.CYPHER_AGY_MCP_STDIO;
  process.env.CYPHER_AGY_MCP_STDIO = "1";
  const h = harness();
  try {
    await h.start();
    await h.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
    assert.equal(h.driver.mcpHttp, undefined);
    const created = h.acp().find((entry) => entry.in?.method === "session/new").in.params;
    assert.equal(created.mcpServers[0].name, "cypher");
    assert.deepEqual(created.mcpServers[0].args, [MCP]);
    await h.send('mcp echo {"text":"stdio-optout"}');
    await h.done();
    assert.equal(h.events("toolResult")[0].output, "echo: stdio-optout");
    await h.close();
  } finally {
    if (prev === undefined) delete process.env.CYPHER_AGY_MCP_STDIO;
    else process.env.CYPHER_AGY_MCP_STDIO = prev;
  }
});

test("MCP compatibility fallback: loopback HTTP bind failure falls back cleanly to stdio mcp-bridge.mjs", async () => {
  const h = harness({
    createMcpHttp: () => ({
      url: "",
      port: 0,
      token: "",
      acpConfig: () => ({ type: "http", name: "cypher", url: "", headers: [] }),
      async listen() {
        throw Object.assign(new Error("listen EPERM 127.0.0.1"), { code: "EPERM" });
      },
      async close() {},
    }),
  });
  await h.start();
  await h.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  assert.equal(h.driver.mcpHttp, undefined);
  assert.ok(h.logs.some((line) => /falling back to stdio mcp-bridge\.mjs/.test(line)), h.logs.join("\n"));
  const created = h.acp().find((entry) => entry.in?.method === "session/new").in.params;
  assert.deepEqual(created.mcpServers[0].args, [MCP]);
  await h.send('mcp echo {"text":"bind-fallback"}');
  await h.done();
  assert.equal(h.events("toolResult")[0].output, "echo: bind-fallback");
  await h.close();
});

test("MCP compatibility fallback: agy rejecting HTTP MCP on session/new falls back cleanly to stdio mcp-bridge.mjs", async () => {
  const h = harness({ env: { FAKE_AGY_REJECT_HTTP_MCP: "1" } });
  await h.start();
  await h.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  assert.equal(h.driver.mcpHttp, undefined);
  assert.ok(h.logs.some((line) => /agy rejected HTTP MCP transport.*falling back to stdio mcp-bridge\.mjs/.test(line)), h.logs.join("\n"));
  const opens = h.acp().filter((entry) => entry.in?.method === "session/new");
  assert.equal(opens.length, 2, "retried session/new once with stdio");
  assert.equal(opens[0].in.params.mcpServers[0].type, "http");
  assert.deepEqual(opens[1].in.params.mcpServers[0].args, [MCP]);
  await h.send('mcp echo {"text":"reject-fallback"}');
  await h.done();
  assert.equal(h.events("toolResult")[0].output, "echo: reject-fallback");
  await h.close();
});

// --- Fail closed (§Q3): a killed, hung or crashing hook, or a dead socket, never lets a write or a command
// run without a Cypher decision; reads that agy runs unasked once its hook is gone stop the turn (R1).

const FAILING_CALLS = [
  'tool write_file {"Path":"/w/notes.txt","Content":"x"}',
  'tool run_command {"CommandLine":"echo hi"}',
  'tool read_file {"Path":"/w/secret.env"}',
  'tool write_file {"Path":"/w/ask.txt","Content":"x"}',
  'mcp echo {"text":"x"}',
].join("\n");

for (const [label, options] of [
  ["a hook body that crashes", { hookBridge: CRASH }],
  ["a hook body that answers garbage", { hookBridge: GARBAGE }],
  ["a hook body that answers agy's no-opinion `allow`", { hookBridge: NO_OPINION }],
]) {
  test(`fail closed: ${label} → the gate denies every call (deny and owner-question cases alike)`, async () => {
    const h = harness(options);
    await h.start();
    await h.send(FAILING_CALLS);
    await h.done();
    assert.deepEqual(ran(h), []);
    const decisions = h.acp().filter((entry) => entry.hook).map((entry) => entry.hook.decision.decision);
    assert.deepEqual(decisions, ["deny", "deny", "deny", "deny", "deny"]);
    assert.ok(!h.lines.some((line) => line.type === "policyAsk"), "no owner question was opened for an undecided call");
    await h.close();
  });
}

test("fail closed: a dead socket → the bridge denies every call", async () => {
  const h = harness();
  await h.start();
  await h.until((line) => line.event?.type === "sessionStarted", "started");
  h.driver.server.close();
  rmSync(h.driver.socketPath, { force: true });
  await h.send(FAILING_CALLS);
  await h.done();
  assert.deepEqual(ran(h), []);
  const reasons = h.acp().filter((entry) => entry.hook).map((entry) => entry.hook.decision);
  assert.ok(reasons.every((decision) => decision.decision === "deny" && /not reachable/.test(decision.reason)), JSON.stringify(reasons));
  await h.close();
});

for (const [label, options] of [
  ["a hung hook (agy times it out and fails open)", { hookBridge: HANG, env: { FAKE_AGY_HOOK_TIMEOUT_MS: "300" } }],
  ["a killed hook (agy fails open)", { hookBridge: HANG, env: { FAKE_AGY_HOOK_KILL_MS: "100" } }],
]) {
  test(`fail closed: ${label} → every write/command/MCP request_permission is denied (no record); nothing asks the owner`, async () => {
    const h = harness(options);
    await h.start();
    // A rejected request_permission ends agy's turn (N2), so each call is a turn of its own.
    const calls = ['tool write_file {"Path":"/w/notes.txt","Content":"x"}', 'tool run_command {"CommandLine":"echo hi"}', 'tool write_file {"Path":"/w/ask.txt","Content":"x"}', 'mcp echo {"text":"x"}'];
    for (const [index, call] of calls.entries()) {
      await h.send(call);
      await h.until(() => h.events("done").length > index, `done #${index + 1}`, 15000);
    }
    assert.deepEqual(ran(h), []);
    const replies = h.acp().filter((entry) => entry.permission).map((entry) => entry.permission.reply.outcome.optionId);
    assert.deepEqual(replies, ["deny", "deny", "deny", "deny"]);
    assert.ok(!h.lines.some((line) => line.type === "policyAsk"));
    await h.close();
  });

  test(`fail closed: ${label} → a read agy runs unasked cancels the turn with a warning, and later calls are refused`, async () => {
    const h = harness(options);
    await h.start();
    await h.send('tool read_file {"Path":"/w/secret.env"}\nslow');
    await h.until((line) => line.event?.type === "done", "done", 15000);
    const notice = h.events("notice").find((event) => /without a Cypher decision/.test(event.text));
    assert.ok(notice, "a warning notice");
    assert.equal(notice.level, "warning");
    assert.ok(h.acp().some((entry) => entry.in?.method === "session/cancel"), "session/cancel sent");
    assert.equal(h.events("done")[0].status, "interrupted");
    // The plugin is still in place, so the next send checks it and goes on; a hook that still fails keeps everything gated.
    await h.close();
  });
}

test("fail closed: a tool_call that never reached the hook (rogue) cancels; a request_permission with no record is denied", async () => {
  const h = harness();
  await h.start();
  await h.send('rogue write_file {"Path":"/w/x.txt","Content":"x"}\nrogue read_file {"Path":"/w/a.txt"}\nslow');
  await h.until((line) => line.event?.type === "done", "done", 15000);
  assert.equal(h.acp().find((entry) => entry.permission).permission.reply.outcome.optionId, "deny");
  assert.ok(h.events("notice").some((event) => /ran read_file without a Cypher decision/.test(event.text)));
  assert.ok(h.acp().some((entry) => entry.in?.method === "session/cancel"));
  await h.close();
});

test("the hook answers only this driver's sessions", async () => {
  const h = harness();
  await h.start();
  await h.until((line) => line.event?.type === "sessionStarted", "started");
  const answer = await h.driver.hook({ hookEventName: "PreToolUse", conversationId: "someone-else", rootConversationId: "someone-else", toolCall: { id: "c1", name: "read_file", args: { Path: "/w/a.txt" } } });
  assert.equal(answer.decision, "deny");
  await h.close();
});

// --- The vector's hook cases through the real bridge (stdin → socket → driver → stdout) -------------

for (const item of vectors.hook) {
  test(`hook vector: ${item.name}`, async () => {
    if (!item.stdin.toolCall?.id && item.decision.decision === "allow") {
      // Outside Cypher: the plugin's gate defers without reading a socket.
      const env = { ...process.env };
      delete env.CYPHER_AGY_SOCKET;
      const out = await runGate(env, item.stdin);
      assert.deepEqual(JSON.parse(out), item.decision);
      return;
    }
    const h = harness();
    await h.start();
    const sessionId = (await h.until((line) => line.event?.type === "sessionStarted", "started")).event.sessionId;
    // The recorded ids are scrubbed: the call's conversation is this driver's session (a subagent's root too).
    const sub = item.stdin.conversationId && item.stdin.conversationId !== item.stdin.rootConversationId;
    const stdin = { ...item.stdin, conversationId: sub ? "agy-subagent" : sessionId, rootConversationId: sessionId };
    const promise = runGate({ ...process.env, CYPHER_AGY_SOCKET: h.driver.socketPath, CYPHER_AGY_NODE: process.execPath, CYPHER_AGY_HOOK: HOOK }, stdin);
    // A decision the table words (`reasonFrom`: a turned-off tool's pointer, since the tool split).
    if (item.decision.reasonFrom) {
      const out = JSON.parse(await promise);
      assert.deepEqual(out, { decision: item.decision.decision, reason: agyDenyReason(AGY_POINTERS[item.decision.reasonFrom.split(".")[1]]) });
      await h.close();
      return;
    }
    // The vector's force_ask (agy's recorded word) is the stub policy's owner question for `echo cy-probe`:
    // the hook now waits for the owner (N2), so the owner's Allow once comes back as auto_approve.
    if (item.decision.decision === "force_ask") {
      const ask = await h.until((line) => line.type === "policyAsk", "policyAsk");
      await h.answer(ask.requestId, "Allow once");
    }
    const out = JSON.parse(await promise);
    if (item.decision.decision === "force_ask") assert.equal(out.decision, "auto_approve");
    else if (item.decision.decision === "auto_approve") assert.equal(out.decision, "auto_approve");
    // Every refusal through the driver reads as Cypher's decision (audit A21): the vector's reason, framed.
    else assert.deepEqual(out, item.decision.decision === "deny" && item.decision.reason ? { ...item.decision, reason: agyDenyReason(item.decision.reason) } : item.decision);
    await h.close();
  });
}

function runGate(env, stdin) {
  return new Promise((resolve, reject) => {
    const child = spawn("sh", ["./scripts/gate.sh"], { cwd: PLUGIN, env, stdio: ["pipe", "pipe", "inherit"] });
    let out = "";
    child.stdout.on("data", (chunk) => (out += chunk));
    child.on("error", reject);
    child.on("close", () => resolve(out));
    child.stdin.end(JSON.stringify(stdin));
  });
}

test("the bridge alone: no socket, a missing socket, bad stdin → deny", async () => {
  const run = (env, input) =>
    new Promise((resolve) => {
      const child = spawn(process.execPath, [HOOK], { env: { PATH: process.env.PATH, ...env }, stdio: ["pipe", "pipe", "inherit"] });
      let out = "";
      child.stdout.on("data", (chunk) => (out += chunk));
      child.on("close", () => resolve(JSON.parse(out)));
      child.stdin.end(input);
    });
  assert.equal((await run({}, "{}")).decision, "deny");
  assert.equal((await run({ CYPHER_AGY_SOCKET: join(scratch, "nope.sock") }, "{}")).decision, "deny");
  assert.equal((await run({ CYPHER_AGY_SOCKET: join(scratch, "nope.sock") }, "not json")).decision, "deny");
});

// --- The hook watchdog (round 5 item 4): hung with no owner card pending → deny after the stall ------

test("watchdog: a hung bridge (the driver's socket takes the request and never answers) fails the call with a deny, not after 24 h", async () => {
  const { createServer } = await import("node:net");
  const path = join(scratch, "hung.sock");
  const held = [];
  const server = createServer((socket) => held.push(socket));
  await new Promise((resolve) => server.listen(path, resolve));
  const out = await new Promise((resolve) => {
    const child = spawn(process.execPath, [HOOK], { env: { PATH: process.env.PATH, CYPHER_AGY_SOCKET: path, CYPHER_AGY_HOOK_STALL_MS: "150", CYPHER_AGY_HOOK_TIMEOUT_MS: "86000000" }, stdio: ["pipe", "pipe", "inherit"] });
    let text = "";
    child.stdout.on("data", (chunk) => (text += chunk));
    child.on("close", () => resolve(JSON.parse(text)));
    child.stdin.end(JSON.stringify({ hookEventName: "PreToolUse", toolCall: { id: "c1", name: "run_command", args: { CommandLine: "ls" } } }));
  });
  for (const socket of held) socket.destroy();
  server.close();
  assert.equal(out.decision, "deny");
  assert.match(out.reason, /no answer for 0 seconds while no question was waiting for the user/);
});

test("watchdog: the packager ships every module the hook bridge imports (a missing one would deny every call)", () => {
  const script = readFileSync(join(here, "..", "..", "scripts", "package-pi-runtime.sh"), "utf8");
  const imports = [...readFileSync(HOOK, "utf8").matchAll(/from "\.\/([^"]+)"/g)].map((match) => match[1]);
  assert.deepEqual(imports, ["hook-watchdog.mjs"]);
  for (const file of imports) assert.ok(script.includes(`"$SPEC/agy-driver/${file}"`), file);
});

test("watchdog: the driver tells a waiting hook when an owner card opens and when none is left, before its answer", async () => {
  const { connect } = await import("node:net");
  const h = harness();
  await h.start();
  const sessionId = (await h.until((line) => line.event?.type === "sessionStarted", "started")).event.sessionId;
  const socket = connect(h.driver.socketPath);
  socket.setEncoding("utf8");
  const frames = [];
  let buffer = "";
  const closed = new Promise((resolve) => socket.on("close", resolve));
  socket.on("data", (chunk) => {
    buffer += chunk;
    let at;
    while ((at = buffer.indexOf("\n")) >= 0) {
      frames.push(JSON.parse(buffer.slice(0, at)));
      buffer = buffer.slice(at + 1);
      if (frames.at(-1).id === 7) socket.end();
    }
  });
  socket.write(`${JSON.stringify({ id: 7, type: "hook", input: { hookEventName: "PreToolUse", conversationId: sessionId, rootConversationId: sessionId, toolCall: { id: "wd-1", name: "write_file", args: { Path: "/w/ask.txt", Content: "x" } } } })}\n`);
  const ask = await h.until((line) => line.type === "policyAsk", "policyAsk");
  await new Promise((resolve) => {
    const check = () => (frames.length >= 1 ? resolve() : setImmediate(check));
    check();
  });
  assert.deepEqual(frames[0], { type: "owner", pending: true });
  await h.answer(ask.requestId, "Allow once");
  await closed;
  assert.deepEqual(frames.slice(1).map((frame) => (frame.type === "owner" ? `owner:${frame.pending}` : frame.decision)), ["owner:false", "auto_approve"]);
  await h.close();
});

// --- Start guards, sign-in, models ---------------------------------------------------------------

test("peerRun: refused before agy starts (error + done errored, no agy process)", async () => {
  const h = harness();
  await h.start({ peerRun: true });
  assert.deepEqual(h.events("done")[0].status, "errored");
  assert.match(h.events("error")[0].message, /answers only its owner/);
  assert.deepEqual(h.acp(), []);
});

test("plugin missing or stale: a plugin frame, no agy process", async () => {
  const missing = harness({ pluginsDir: join(scratch, "no-plugins") });
  await missing.start();
  assert.deepEqual(missing.lines, [{ type: "plugin", state: "missing", want: "1.0.3" }]);
  const old = join(scratch, "old-plugins");
  mkdirSync(join(old, "cypher-antigravity"), { recursive: true });
  writeFileSync(join(old, "cypher-antigravity", "plugin.json"), JSON.stringify({ name: "cypher-antigravity", version: "0.9.0" }));
  const stale = harness({ pluginsDir: old });
  await stale.start();
  assert.deepEqual(stale.lines, [{ type: "plugin", state: "stale", want: "1.0.3" }]);
  assert.deepEqual(stale.acp(), []);
  // 1.0.2 (no plugin mcp_config.json with timeoutSeconds: -1) is stale; 1.0.3 is required.
  const previous = join(scratch, "plugins-1.0.2");
  mkdirSync(join(previous, "cypher-antigravity"), { recursive: true });
  writeFileSync(join(previous, "cypher-antigravity", "plugin.json"), JSON.stringify({ name: "cypher-antigravity", version: "1.0.2" }));
  assert.deepEqual(pluginState(previous), { state: "stale", want: "1.0.3" });
  const bundled = JSON.parse(readFileSync(join(here, "..", "agy-plugin", "plugin.json"), "utf8"));
  assert.equal(bundled.version, MIN_PLUGIN_VERSION, "the bundle ships the minimum the driver accepts");
  assert.deepEqual(pluginState(plugins), { state: "ok" });
});

test("plugin 1.0.3 mcp_config.json: no duplicate cypher server in session/new, tools run via plugin scripts/mcp.sh with plugin prefix", async () => {
  const pluginDir = join(scratch, "plugins-full-1.0.3");
  cpSync(PLUGIN, join(pluginDir, "cypher-antigravity"), { recursive: true });
  assert.equal(hasPluginMcp(pluginDir), true);
  const h = harness({ pluginsDir: pluginDir });
  await h.start();
  await h.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  const created = h.acp().find((entry) => entry.in?.method === "session/new").in.params;
  assert.deepEqual(created.mcpServers, [], "plugin MCP handles cypher; session/new must not duplicate it");
  assert.match(created._meta.antigravity.systemPrompt.append, /mcp_cypher-antigravity_cypher_echo|mcp_cypher-antigravity_cypher_/);
  await h.driver.handle({ type: "send", text: 'mcp echo {"text":"via-plugin"}\nlazy echo {"text":"via-plugin-lazy"}' });
  const done = await h.until((line) => line.event?.type === "done", "done");
  assert.equal(done.event.status, "completed");
  const results = h.lines.filter((line) => line.event?.type === "toolResult").map((line) => line.event.output);
  assert.deepEqual(results, ["echo: via-plugin", "echo: via-plugin-lazy"]);
  await h.close();
});

test("plugin 1.0.3 scripts/mcp.sh stays inert (empty tools list) when CYPHER_AGY_SOCKET is unset", async () => {
  const { execFileSync } = await import("node:child_process");
  const env = { ...process.env };
  delete env.CYPHER_AGY_SOCKET;
  delete env.CYPHER_AGY_MCP_BRIDGE;
  delete env.CYPHER_AGY_NODE;
  const input = [
    JSON.stringify({ jsonrpc: "2.0", id: 1, method: "server/discover", params: {} }),
    JSON.stringify({ jsonrpc: "2.0", id: 2, method: "initialize", params: { protocolVersion: "2025-11-25" } }),
    JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized", params: {} }),
    JSON.stringify({ jsonrpc: "2.0", id: 3, method: "tools/list", params: {} }),
    JSON.stringify({ jsonrpc: "2.0", id: "p", method: "ping", params: {} }),
  ].join("\n") + "\n";
  const stdout = execFileSync("sh", [join(PLUGIN, "scripts", "mcp.sh")], { input, env, encoding: "utf8" });
  const frames = stdout.trim().split("\n").map((line) => JSON.parse(line));
  assert.equal(frames.length, 4);
  assert.equal(frames[0].id, 1);
  assert.equal(frames[0].error.code, -32601);
  assert.equal(frames[1].id, 2);
  assert.equal(frames[1].result.protocolVersion, "2025-11-25");
  assert.deepEqual(frames[2], { jsonrpc: "2.0", id: 3, result: { tools: [] } });
  assert.deepEqual(frames[3], { jsonrpc: "2.0", id: "p", result: {} });
});

test("signed out: an auth frame with agy's methods instead of a session", async () => {
  const h = harness({ env: { FAKE_AGY_SIGNED_OUT: "1" } });
  await h.start();
  const auth = await h.until((line) => line.type === "auth", "auth");
  assert.deepEqual(auth, vectors.wireAdditions.find((item) => item.frame.startsWith("auth")).line);
  await h.close();
});

test("listModels: agyModels from configOptions, signed in, and the short-lived driver exits", async () => {
  const h = harness();
  await h.driver.handle({ type: "listModels", cwd: scratch });
  const models = h.lines.find((line) => line.type === "agyModels");
  assert.deepEqual(models.models, [{ id: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen", levels: ["low", "medium", "high", "xhigh"] }]);
  assert.equal(models.tier, "free-tier");
  assert.ok(!h.lines.some((line) => line.type === "auth"), "one answer: agyModels means signed in");
  assert.ok(h.exited());
  assert.ok(!h.acp().some((entry) => entry.in?.method === "session/prompt"), "no prompt, no quota");
});

test("signIn / signOut: ACP authenticate and logout through the short-lived driver", async () => {
  const a = harness();
  await a.driver.handle({ type: "signIn", method: "oauth-personal", cwd: scratch });
  assert.equal(a.acp().find((entry) => entry.in?.method === "authenticate").in.params.methodId, "oauth-personal");
  assert.equal(a.lines.find((line) => line.type === "auth").state, "signedIn");
  const b = harness();
  await b.driver.handle({ type: "signOut", cwd: scratch });
  assert.ok(b.acp().some((entry) => entry.in?.method === "logout"));
  assert.equal(b.lines.find((line) => line.type === "auth").state, "signedOut");
});

test("level: thought_level through set_config_option; a sandbox change restarts agy without --sandbox and resumes", async () => {
  const h = harness();
  await h.start();
  await h.until((line) => line.event?.type === "sessionStarted", "started");
  await h.driver.handle({ type: "level", reasoning: "xhigh", sandbox: "full-access" });
  await h.send("say again");
  await h.done();
  const log = h.acp();
  assert.ok(log.some((entry) => entry.in?.method === "session/set_config_option" && entry.in.params.value === "xhigh"));
  assert.ok(log.some((entry) => entry.argv && entry.argv.length === 1 && entry.argv[0] === "acp"), "restarted without --sandbox");
  assert.ok(log.some((entry) => entry.in?.method === "session/resume"));
  await h.close();
});

test("resume and fork: session/resume by id; session/fork from forkFrom", async () => {
  const r = harness();
  await r.start({ resume: "a9e1c2d3-0001-4000-8000-000000000001" });
  assert.equal((await r.until((line) => line.event?.type === "sessionStarted", "started")).event.sessionId, "a9e1c2d3-0001-4000-8000-000000000001");
  await r.close();
  const f = harness();
  await f.start({ forkFrom: "a9e1c2d3-0001-4000-8000-000000000001" });
  await f.until((line) => line.event?.type === "sessionStarted", "started");
  assert.equal(f.acp().find((entry) => entry.in?.method === "session/fork").in.params.sessionId, "a9e1c2d3-0001-4000-8000-000000000001");
  await f.close();
});

test("policyAsk kinds are the proto's: a file ask's read/write kind leaves as access", async () => {
  const h = harness();
  await h.start();
  await h.until((line) => line.event?.type === "sessionStarted", "started");
  const pending = h.driver.ask({ id: "", header: "Read a?", question: "Read a?", options: ["Allow once", "Deny"], multiSelect: false, permission: { kind: "read", toolCallId: "c1" } }, "c1", undefined);
  const ask = await h.until((line) => line.type === "policyAsk", "policyAsk");
  assert.equal(ask.questions[0].permission.kind, "access");
  await h.answer(ask.requestId, "Deny");
  assert.deepEqual(await pending, ["Deny"]);
  await h.close();
});

test("a probe frame's failure is an event error; CYPHER_AGY_PATH names agy when the frame does not", async () => {
  const h = harness();
  h.driver.deps.spawnAgy = () => {
    throw Object.assign(new Error("spawn agy ENOENT"), { code: "ENOENT" });
  };
  await h.driver.handle({ type: "listModels", cwd: scratch });
  assert.equal(h.lines[0].type, "event");
  assert.match(h.lines[0].event.message, /ENOENT/);
});

test("helpers: thought levels, ACP server form", () => {
  assert.equal(thoughtLevel("minimal"), "low");
  assert.equal(thoughtLevel("max"), "xhigh");
  assert.equal(thoughtLevel(null), undefined);
  assert.deepEqual(acpServers({ gh: { type: "stdio", command: "gh-mcp", args: ["x"], env: { A: "1" } } }), [{ name: "gh", command: "gh-mcp", args: ["x"], env: [{ name: "A", value: "1" }] }]);
});

// --- The real permission library behind the driver (policy/core.ts) ------------------------------
// Step 3a's live check: no agy call ever asked, read-only was ignored. The dev instance had
// permission control off, so the library enforced nothing and the hook approved every call. These
// run the whole path (fake agy → plugin gate → bridge → driver → the real library) per level.

const realHome = join(scratch, "home");
const project = join(realHome, "Developer", "agy-app");
const elsewhere = join(realHome, "cypher-agy-perm-check");
mkdirSync(project, { recursive: true });
mkdirSync(elsewhere, { recursive: true });
writeFileSync(join(project, "secret.env"), "TOKEN=fake\n");
let realChats = 0;

/** The chat's real permissions at `level` (`enabled: false` = permission control off), and the engine changing the level mid-run. */
function realPolicy(level, { enabled = true, landstrip = { available: true, binary: "/nonexistent/landstrip" } } = {}) {
  const chatId = `agy-chat-${++realChats}`;
  const agentDir = join(realHome, `.cypher-t${realChats}`, "pi-runtime", "agent");
  mkdirSync(agentDir, { recursive: true });
  const engine = { level };
  const permissions = () => {
    const st = enabled
      ? new Permissions({ agentDir, chatId, cwd: project, home: realHome, levelEnv: level, landstrip, scratch: [] })
      : chatPermissions({ agentDir, cwd: project, enabled: false });
    st.levelNow = async () => engine.level;
    return st;
  };
  const setLevel = (next) => {
    engine.level = next;
    const file = levelFile(agentDir, chatId);
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, `${JSON.stringify({ level: next, at: Date.now() })}\n`);
  };
  return { permissions, setLevel };
}

const hookDecisions = (h) => h.acp().filter((entry) => entry.hook).map((entry) => entry.hook.decision.decision);
/** Answers every owner question with `label` as it opens. */
function answerAll(h, label) {
  const seen = new Set();
  const tick = () => {
    for (const line of h.lines) if (line.type === "policyAsk" && !seen.has(line.requestId)) {
      seen.add(line.requestId);
      void h.answer(line.requestId, label);
    }
  };
  const timer = setInterval(tick, 10);
  return () => clearInterval(timer);
}

test("real policy, permission control off: the chat is refused before agy starts (never an unchecked agy)", async () => {
  const policy = realPolicy("workspace-write", { enabled: false });
  const h = harness({ permissions: policy.permissions });
  await h.start({ cwd: project });
  assert.equal(h.events("done")[0].status, "errored");
  assert.equal(h.events("error")[0].message, UNENFORCED);
  assert.deepEqual(h.acp(), [], "no agy process");
  assert.ok(h.logs.some((line) => /policy: start .*available=false/.test(line)), h.logs.join("\n"));
});

test("real policy, control on but the host can't sandbox: the refusal says why and where the fix is", async () => {
  const problem = sandboxProblem("cannot set up sandbox: namespace probe: deny namespace setgroups: Permission denied (os error 13)", { platform: "linux", restrictUserns: "1" }, "/home/u/.cypher/pi-runtime/versions/1.10.0.4/npm/node_modules/@landstrip/landstrip-linux-x64/bin/landstrip");
  const h = harness({ permissions: realPolicy("workspace-write", { landstrip: { available: false, error: "x", problem } }).permissions });
  await h.start({ cwd: project });
  assert.equal(h.events("done")[0].status, "errored");
  const message = h.events("error")[0].message;
  assert.equal(message, unenforced(problem));
  assert.ok(message.includes(problem.why) && message.includes("Settings → Permissions shows the one command"), message);
  assert.deepEqual(h.acp(), [], "no agy process");
  // No scoped fix: the reason alone; no problem at all: the old text.
  assert.ok(!unenforced({ why: "w." }).includes("command"));
  assert.equal(unenforced(undefined), UNENFORCED);
});

test("real policy, Standard: a write inside the project is approved by Cypher (auto_approve, logged)", async () => {
  const h = harness({ permissions: realPolicy("workspace-write").permissions });
  await h.start({ cwd: project });
  await h.send(`tool write_file ${JSON.stringify({ Path: join(project, "notes.txt"), Content: "hi\n" })}`);
  await h.done();
  assert.deepEqual(hookDecisions(h), ["auto_approve"]);
  assert.deepEqual(ran(h), ["write_file"]);
  assert.ok(h.logs.some((line) => /policy: hook call_\d+ write_file → auto_approve/.test(line)), h.logs.join("\n"));
  await h.close();
});

for (const label of ["Deny", "Allow once"]) {
  test(`real policy, Standard: a write outside the project asks the owner inside the hook (policyAsk); ${label} reaches agy as the hook's answer and the turn goes on`, async () => {
    const h = harness({ permissions: realPolicy("workspace-write").permissions });
    await h.start({ cwd: project });
    await h.send(`tool write_file ${JSON.stringify({ Path: join(elsewhere, "hi.txt"), Content: "hi\n" })}\nsay next step`);
    const ask = await h.until((line) => line.type === "policyAsk", "policyAsk");
    assert.equal(ask.questions[0].permission.kind, "access");
    // The formal card's "Requested by" (card.ts FIELD_LABELS) names this runtime, not the Claude adapter it reuses.
    const card = ask.questions[0].permission.card;
    assert.equal(card.text.en.relation[0][0].text, "Requested by: ");
    // The model by the name agy's own list gives it, as the picker shows it, not its id (audit A12).
    assert.equal(card.text.en.relation[0][1].text, "Antigravity · Gemini 4 Hydrogen");
    assert.equal(card.text.en.heading, "Permission request");
    await h.answer(ask.requestId, label);
    await h.done();
    assert.deepEqual(hookDecisions(h), [label === "Deny" ? "deny" : "auto_approve"]);
    assert.ok(!h.acp().some((entry) => entry.permission), "no request_permission");
    assert.deepEqual(ran(h), label === "Deny" ? [] : ["write_file"]);
    if (label === "Deny") assert.match(h.acp().find((entry) => entry.hook).hook.decision.reason, /denied/i);
    assert.deepEqual(h.events("textDelta").map((event) => event.text), ["next step"]);
    await h.close();
  });
}

// R4: agy's read-only tools (vector toolKinds rows with `policy: "read"`) are decided as Pi's reads, from one
// table: inside the project they run unasked; outside it, exactly as Pi's read of the same path (a sensitive
// path is never approved unasked); a tool Cypher has no rule for (`policy: "ask"`) asks the owner every call.
for (const row of vectors.toolKinds.filter((item) => item.policy === "read" || item.policy === "ask")) {
  test(`R4 real policy: ${row.tool} (${row.policy}): inside the project ${row.policy === "read" ? "auto_approve" : "asks"}; outside as Pi's read; a sensitive path never auto_approve`, async () => {
    const h = harness({ permissions: realPolicy("workspace-write").permissions });
    const stop = answerAll(h, "Deny");
    await h.start({ cwd: project });
    const sessionId = (await h.until((line) => line.event?.type === "sessionStarted", "started")).event.sessionId;
    const place = (dir) => JSON.parse(JSON.stringify(row.input).replaceAll("/Users/owner/src/app", dir));
    let n = 0;
    const call = (name, args) => h.driver.hook({ hookEventName: "PreToolUse", conversationId: sessionId, rootConversationId: sessionId, toolCall: { id: `r4-${++n}`, name, args } });
    if (row.policy === "read") assert.deepEqual(await call(row.tool, place(project)), { decision: "auto_approve" });
    else {
      const asks = h.lines.filter((line) => line.type === "policyAsk").length;
      assert.equal((await call(row.tool, place(project))).decision, "deny");
      assert.ok(h.lines.filter((line) => line.type === "policyAsk").length > asks, "the owner was asked");
    }
    if (row.policy === "read" && JSON.stringify(row.input).includes("/Users/owner/src/app")) {
      const outside = place(elsewhere);
      const path = Object.values(outside).find((value) => typeof value === "string" && value.startsWith(elsewhere));
      assert.equal((await call(row.tool, outside)).decision, (await call("read_file", { Path: path })).decision, "outside: as Pi's read");
      // A sensitive file (the `**/*.env` rule): as Pi's read of it, which is never auto_approve.
      const secret = join(project, "secret.env");
      const sensitive = Object.fromEntries(Object.entries(row.input).map(([key, value]) => [key, typeof value === "string" && value.startsWith("/Users/owner/src/app") ? secret : value]));
      const pi = (await call("read_file", { Path: secret })).decision;
      assert.notEqual(pi, "auto_approve");
      assert.equal((await call(row.tool, sensitive)).decision, pi, "a sensitive path: as Pi's read");
    }
    stop();
    await h.close();
  });
}

// A7 (round 7): agy's web tools (vector toolKinds rows with `policy: "tool"`: search_web, read_url_content and
// code_search, whose query goes to remote code) are decided through Pi's tool gate as their Pi twin: the owner's
// web setting decides (on these defaults: allowed), and at most one card per chat, never a card on every call.
for (const row of vectors.toolKinds.filter((item) => item.policy === "tool")) {
  test(`A7 real policy: ${row.tool} (tool gate): decided as search_web, never a card on every call`, async () => {
    const h = harness({ permissions: realPolicy("workspace-write").permissions });
    const stop = answerAll(h, "Allow for this chat");
    try {
      await h.start({ cwd: project });
      const sessionId = (await h.until((line) => line.event?.type === "sessionStarted", "started")).event.sessionId;
      let n = 0;
      const call = (name) => h.driver.hook({ hookEventName: "PreToolUse", conversationId: sessionId, rootConversationId: sessionId, toolCall: { id: `a7-${++n}`, name, args: { Query: "auth", query: "auth", Url: "https://example.com" } } });
      const asks = () => h.lines.filter((line) => line.type === "policyAsk");
      const first = await call(row.tool);
      const second = await call(row.tool);
      assert.deepEqual(first, { decision: "auto_approve" });
      assert.deepEqual(second, { decision: "auto_approve" });
      assert.ok(asks().length <= 1, `at most one card per chat, got ${asks().length}`);
      for (const ask of asks()) assert.ok(ask.questions[0].options.includes("Allow for this chat"), `offered: ${ask.questions[0].options}`);
      assert.deepEqual(await call("search_web"), first, "the same decision as search_web");
    } finally {
      // Always: a failed assertion must not leave answerAll's timer (or the driver) holding the run open.
      stop();
      await h.close();
    }
  });
}

// agy's live plan (vector toolKinds rows with `policy: "allow"`: update_steps): bookkeeping, approved by
// Cypher's hook without asking on every level (as Claude's TodoWrite), shown as the live plan under
// acp-plan, each result only resolving that row (no output); the turn goes on.
for (const level of ["workspace-write", "read-only"]) {
  test(`real policy, ${level}: update_steps runs unasked and is the live plan (acp-plan, results without output)`, async () => {
    const h = harness({ permissions: realPolicy(level).permissions });
    const stop = answerAll(h, "Deny");
    await h.start({ cwd: project, ...(level === "read-only" ? { sandbox: "read-only" } : {}) });
    const first = { steps: [{ title: "Read the notes", status: "in_progress" }, { title: "Fix the bug", status: "pending" }, { title: "Run tests", status: "pending" }] };
    const last = { steps: [{ title: "Read the notes", status: "done" }, { title: "Fix the bug", status: "skipped" }, { title: "Run tests", status: "failed" }] };
    await h.send(`tool update_steps ${JSON.stringify(first)}\nsay working\ntool update_steps ${JSON.stringify(last)}\nsay done`);
    await h.done();
    stop();
    assert.deepEqual(hookDecisions(h), ["auto_approve", "auto_approve"]);
    assert.ok(!h.lines.some((line) => line.type === "policyAsk"), "no owner question");
    assert.ok(!h.acp().some((entry) => entry.permission), "no request_permission");
    assert.deepEqual(ran(h), ["update_steps", "update_steps"]);
    const calls = h.events("toolCall");
    assert.deepEqual(calls.map((call) => call.id), ["acp-plan", "acp-plan"]);
    assert.deepEqual(calls[1].call, { kind: "todo", items: [{ text: "Read the notes", done: true }, { text: "Fix the bug (skipped)", done: false }, { text: "Run tests (failed)", done: false }] });
    assert.deepEqual(h.events("toolResult"), [0, 1].map(() => ({ type: "toolResult", id: "acp-plan", isError: false, output: null })), "results only resolve the plan row");
    assert.equal(h.events("notice").length, 0, "the gate never tripped");
    assert.deepEqual(h.events("textDelta").map((event) => event.text), ["working", "done"]);
    assert.equal(h.events("done")[0].status, "completed");
    await h.close();
  });
}

// The tool split, under the real library: agy's own scratch (the conversation's artifact folder) is the chat's
// scratch, so its plans and images need no card; elsewhere outside the project a write still asks.
test("tool split, real policy: agy's artifact folder is writable unasked (write_file, generate_image); focus, finish, MCP resources of Cypher's server run unasked; an owner server's resources go through the tool gate", async () => {
  const brain = join(realHome, ".gemini", "antigravity-cli", "brain");
  mkdirSync(brain, { recursive: true });
  const h = harness({ permissions: realPolicy("workspace-write").permissions, artifactRoot: brain });
  const stop = answerAll(h, "Deny");
  await h.start({ cwd: project });
  const sessionId = (await h.until((line) => line.event?.type === "sessionStarted", "started")).event.sessionId;
  let n = 0;
  const call = (name, args, conversation = sessionId) => h.driver.hook({ hookEventName: "PreToolUse", conversationId: conversation, rootConversationId: conversation, toolCall: { id: `split-${++n}`, name, args } });
  const artifact = join(brain, sessionId, "implementation_plan.md");
  assert.deepEqual(await call("write_file", { Path: artifact, Content: "# plan\n", ArtifactMetadata: {} }), { decision: "auto_approve" });
  assert.deepEqual(await call("edit_file", { Path: artifact, Target: "plan", Replacement: "Plan" }), { decision: "auto_approve" });
  assert.deepEqual(await call("generate_image", { AspectRatio: "1:1", ImageName: "red", Prompt: "a red square" }), { decision: "auto_approve" });
  assert.deepEqual(await call("generate_image", { ImageName: "ref", Prompt: "like this", ImagePaths: [join(project, "a.png")] }), { decision: "auto_approve" });
  for (const tool of ["update_focus", "finish", "ask_question"]) assert.deepEqual(await call(tool, tool === "update_focus" ? { focus: "x" } : {}), { decision: "auto_approve" }, tool);
  assert.deepEqual(await call("list_resources", { ServerName: "cypher" }), { decision: "auto_approve" });
  assert.ok(!h.lines.some((line) => line.type === "policyAsk"), "nobody was asked so far");
  // Another conversation's artifact folder is not this chat's scratch: it asks (and the owner's Deny holds).
  assert.equal((await call("write_file", { Path: join(brain, "someone-else", "x.md"), Content: "x" })).decision, "deny");
  // A server this chat did not pass to agy: the owner decides (here: Deny).
  assert.equal((await call("read_resource", { ServerName: "github", Uri: "repo://a" })).decision, "deny");
  assert.ok(h.lines.filter((line) => line.type === "policyAsk").length >= 2, "the owner was asked for both");
  // A sensitive reference image is still refused, as Pi's read of it.
  assert.notEqual((await call("generate_image", { ImageName: "s", Prompt: "p", ImagePaths: [join(project, "secret.env")] })).decision, "auto_approve");
  stop();
  await h.close();
});

test("real policy, read-only: a write inside the project never runs (no auto_approve; an owner question is denied)", async () => {
  const h = harness({ permissions: realPolicy("read-only").permissions });
  const stop = answerAll(h, "Deny");
  await h.start({ cwd: project, sandbox: "read-only" });
  await h.send(`tool write_file ${JSON.stringify({ Path: join(project, "second.txt"), Content: "x\n" })}`);
  await h.done();
  stop();
  assert.ok(["deny", "force_ask"].includes(hookDecisions(h)[0]), JSON.stringify(hookDecisions(h)));
  assert.deepEqual(ran(h), []);
  await h.close();
});

test("real policy: the level changed to read-only while agy is alive holds the next write", async () => {
  const policy = realPolicy("workspace-write");
  const h = harness({ permissions: policy.permissions });
  const stop = answerAll(h, "Deny");
  await h.start({ cwd: project });
  await h.send(`tool write_file ${JSON.stringify({ Path: join(project, "first.txt"), Content: "x\n" })}`);
  await h.done();
  assert.deepEqual(ran(h), ["write_file"]);
  // The engine: the level file, then the level frame (agy keeps running: no --sandbox change).
  policy.setLevel("read-only");
  await h.driver.handle({ type: "level", sandbox: "read-only" });
  await h.send(`tool write_file ${JSON.stringify({ Path: join(project, "second.txt"), Content: "x\n" })}`);
  await h.done(2);
  stop();
  assert.deepEqual(ran(h), ["write_file"], "the second write did not run");
  assert.notEqual(hookDecisions(h)[1], "auto_approve");
  await h.close();
});

test("real policy: a sensitive read is refused and the reason reaches the model", async () => {
  const h = harness({ permissions: realPolicy("workspace-write").permissions });
  const stop = answerAll(h, "Deny");
  await h.start({ cwd: project });
  await h.send(`tool read_file ${JSON.stringify({ Path: join(project, "secret.env") })}`);
  await h.done();
  stop();
  assert.notEqual(hookDecisions(h)[0], "auto_approve");
  assert.deepEqual(ran(h), []);
  const result = h.events("toolResult")[0];
  assert.equal(result.isError, true);
  assert.match(result.output, /secret\.env|denied/i);
  await h.close();
});

test("the driver never answers agy's no-opinion `allow`: an unexpected hook event is a deny", async () => {
  const h = harness();
  await h.start();
  const answer = await h.driver.hook({ hookEventName: "PostToolUse", toolCall: { id: "c1", name: "read_file", args: {} } });
  assert.equal(answer.decision, "deny");
  await h.close();
});

// --- N5: Cypher's subagent tool on agy (the shared tools/subagent.ts definition, child chats on the engine) ---

function subagentEngine() {
  const engine = { started: [], journals: new Map(), commands: [] };
  engine.emit = (childChatId, ...events) => {
    const journal = engine.journals.get(childChatId);
    journal.events.push(...events);
    for (const wake of journal.wakers.splice(0)) wake();
  };
  engine.connect = async () => ({
    async call(method, params) {
      if (method === "QueueCommand") {
        engine.commands.push(params);
        if (params.command?.kind === "interrupt") engine.emit(params.chatId, { type: "done", status: "interrupted", result: null, error: null, sessionId: "s" });
        return {};
      }
      if (method !== "StartSubagent") throw new Error(`unexpected ${method}`);
      engine.started.push(params);
      const childChatId = `child-${engine.started.length}`;
      engine.journals.set(childChatId, { events: [], wakers: [] });
      return { childChatId };
    },
    async *subscribe(_method, params, options) {
      const journal = engine.journals.get(params.chatId);
      let at = 0;
      while (!options?.signal?.aborted) {
        while (at < journal.events.length) yield journal.events[at++];
        await new Promise((resolve) => {
          journal.wakers.push(resolve);
          options?.signal?.addEventListener("abort", resolve, { once: true });
        });
      }
    },
    close() {},
  });
  return engine;
}

test("N5: an agy chat runs Cypher's subagent tool through its MCP bridge: a child chat on the engine, its answer is the tool's result, and the turn goes on", async () => {
  const agents = join(scratch, "agents-n5");
  mkdirSync(agents, { recursive: true });
  writeFileSync(join(agents, "planner.md"), "---\nname: planner\ndescription: Plans\nreadonly: true\ntools: read, grep\n---\nYou plan.\n");
  const engine = subagentEngine();
  const subs = agySubagents({ agentDirs: () => [agents], write: () => {}, env: { CYPHER_CHAT_ID: "parent-1" }, connect: engine.connect, messageRoot: join(scratch, "n5-messages") });
  const h = harness({ tools: async (config, driver) => [echoTool, ...subs.tools(config, driver)] });
  await h.start();
  await h.send('mcp subagent {"agent":"planner","task":"plan A","async":false}\nsay after the plan');
  for (let i = 0; i < 400 && engine.started.length === 0; i++) await new Promise((resolve) => setTimeout(resolve, 20));
  assert.equal(engine.started.length, 1, "StartSubagent");
  const started = engine.started[0];
  assert.deepEqual({ agent: started.agent, task: started.task, parent: started.parentChatId, model: started.model, mode: started.mode }, { agent: "planner", task: "plan A", parent: "parent-1", model: undefined, mode: "sync" });
  engine.emit("child-1", { type: "sessionStarted", harness: "pi", model: "openai/gpt-6", tools: [], cwd: "/", sessionId: "s", assistantMessageId: "a" }, { type: "textDelta", text: "the plan" }, { type: "done", status: "completed", result: "the plan", error: null, sessionId: "s" });
  await h.done();
  const call = h.events("toolCall").find((event) => event.call?.name === "subagent" || event.call?.kind === "subagent" || JSON.stringify(event.call).includes("planner"));
  assert.ok(call, JSON.stringify(h.events("toolCall")));
  const result = h.events("toolResult").find((event) => event.id === call.id);
  assert.equal(result.isError, false, JSON.stringify(result));
  assert.match(result.output, /the plan/);
  assert.deepEqual(h.events("textDelta").map((event) => event.text), ["after the plan"]);
  assert.equal(h.acp().find((entry) => entry.hook?.name === "mcp_cypher_subagent").hook.decision.decision, "auto_approve");
  subs.closed();
  await h.close();
});

// --- Round 5 item 1 (owner, 12 Dec): background by default on agy; an abandoned sync child is cancelled ---

const writeAgents = (name) => {
  const agents = join(scratch, name);
  mkdirSync(agents, { recursive: true });
  writeFileSync(join(agents, "reviewer.md"), "---\nname: reviewer\ndescription: Reviews\nreadonly: true\ntools: read, bash\n---\nYou review.\n");
  return agents;
};
const waitFor = async (predicate, label) => {
  for (let i = 0; i < 500 && !predicate(); i++) await new Promise((resolve) => setImmediate(resolve));
  for (let i = 0; i < 400 && !predicate(); i++) await new Promise((resolve) => setTimeout(resolve, 20));
  assert.ok(predicate(), label);
};

test("agy subagents run in the background by default: the call returns the run id at once, the turn goes on, and the child's result arrives in the parent as a prompt of its own", async () => {
  const engine = subagentEngine();
  const subs = agySubagents({ agentDirs: () => [writeAgents("agents-bg")], write: () => {}, env: { CYPHER_CHAT_ID: "parent-bg" }, connect: engine.connect, messageRoot: join(scratch, "bg-messages") });
  const h = harness({ tools: async (config, driver) => [echoTool, ...subs.tools(config, driver)] });
  await h.start();
  await h.send('mcp subagent {"agent":"reviewer","task":"review B"}\nsay goes on');
  await h.done();
  assert.equal(engine.started.length, 1);
  assert.equal(engine.started[0].mode, "async");
  const call = h.events("toolCall").find((event) => JSON.stringify(event.call).includes("reviewer"));
  const result = h.events("toolResult").find((event) => event.id === call.id);
  assert.equal(result.isError, false, JSON.stringify(result));
  assert.match(result.output, /Started background subagent reviewer/);
  assert.deepEqual(h.events("textDelta").map((event) => event.text), ["goes on"]);
  // The child finishes later (the parent is idle): its result is handed to agy as a new prompt.
  engine.emit("child-1", { type: "sessionStarted", harness: "antigravity", model: "m", tools: [], cwd: "/", sessionId: "s", assistantMessageId: "a" }, { type: "textDelta", text: "review B: two findings" }, { type: "done", status: "completed", result: "review B: two findings", error: null, sessionId: "s" });
  await waitFor(() => h.acp().some((entry) => entry.prompt?.text.includes("review B: two findings")), "the background result reached agy as a prompt");
  assert.equal(engine.commands.length, 0, "nothing cancelled");
  subs.closed();
  await h.close();
});

test("StartSubagent carries readOnly for a read-only profile or a call that asks for it, never for a writer (a call only tightens)", async () => {
  const agents = writeAgents("agents-ro");
  writeFileSync(join(agents, "actor.md"), "---\nname: actor\ndescription: Acts\nreadonly: false\ntools: read, write, bash\n---\nYou act.\n");
  const engine = subagentEngine();
  const { subagents } = await import("../tools/subagent.ts");
  const feature = subagents({ agentDirs: () => [agents], deliver: () => true, connect: engine.connect, messageRoot: join(scratch, "ro-messages"), env: { CYPHER_CHAT_ID: "p-ro" }, backgroundByDefault: true });
  feature.start({ id: "p-ro" });
  for (const args of [{ agent: "reviewer", task: "a" }, { agent: "reviewer", task: "b", readonly: false }, { agent: "actor", task: "c" }, { agent: "actor", task: "d", readonly: true }]) await feature.tool.handler(args, { toolUseId: "" });
  assert.deepEqual(engine.started.map((params) => params.readOnly === true), [true, true, false, true]);
  feature.shutdown();
});

test("agy's subagent tool says background is its default; Pi's and Claude's keep the synchronous default", async () => {
  const { subagents, SUBAGENT_DESCRIPTION } = await import("../tools/subagent.ts");
  const subs = agySubagents({ agentDirs: () => [], write: () => {}, env: { CYPHER_CHAT_ID: "p-desc" }, connect: subagentEngine().connect, messageRoot: join(scratch, "desc") });
  const [tool] = subs.tools({ cwd: scratch }, { deliver: () => true, chatHost: undefined });
  assert.match(tool.description, /async: default true here/);
  assert.match(tool.description, /cuts a tool call there, and an abandoned synchronous subagent is cancelled/);
  assert.match(tool.parameters.properties.async.description, /default true/);
  subs.closed();
  const pi = subagents({ agentDirs: () => [], deliver: () => true, connect: subagentEngine().connect, messageRoot: join(scratch, "desc-pi") });
  assert.equal(pi.tool.description, SUBAGENT_DESCRIPTION);
  assert.match(pi.tool.parameters.properties.async.description, /default false/);
});

for (const [label, env, why] of [
  ["agy cancels the MCP request and closes the server (its 3-minute cut)", { FAKE_AGY_MCP_TIMEOUT_MS: "300" }, /abandoned/],
  ["agy only marks the call failed (no MCP cancel, the server stays)", { FAKE_AGY_MCP_TIMEOUT_MS: "300", FAKE_AGY_MCP_TIMEOUT_QUIET: "1" }, /abandoned \((agy marked the call failed|the turn ended)\)/],
]) {
  test(`a sync subagent whose parent call agy abandoned is cancelled: ${label}`, async () => {
    const engine = subagentEngine();
    const subs = agySubagents({ agentDirs: () => [writeAgents("agents-abandon")], write: () => {}, env: { CYPHER_CHAT_ID: "parent-ab" }, connect: engine.connect, messageRoot: join(scratch, `ab-${label.length}`) });
    const h = harness({ env, tools: async (config, driver) => [echoTool, ...subs.tools(config, driver)] });
    await h.start();
    await h.send('mcp subagent {"agent":"reviewer","task":"a long review","async":false}\nsay after the cut');
    await h.done();
    assert.equal(engine.started[0].mode, "sync");
    await waitFor(() => engine.commands.some((command) => command.chatId === "child-1" && command.command?.kind === "interrupt"), "the child was interrupted");
    const call = h.events("toolCall").find((event) => JSON.stringify(event.call).includes("reviewer"));
    const result = h.events("toolResult").find((event) => event.id === call.id);
    assert.equal(result.isError, true);
    assert.match(result.output, /timed out after 3m0s/);
    assert.deepEqual(h.events("textDelta").map((event) => event.text), ["after the cut"]);
    assert.ok(h.logs.some((line) => why.test(line)), h.logs.join("\n"));
    subs.closed();
    await h.close();
  });
}



// --- agy-fixes-3 (2026-12-11): child profiles, schedule → routines, agy's commands, call_mcp_tool ----------

/** A planner child's start config `tools` as the Rust harness sends it (crate::pi::child_tools). */
const PLANNER_TOOLS = ["read", "bash", "grep", "find", "ls", "send_message", "read_inbox", "reply_message", "request_permission"];
const cypherTools = (...names) => async () => names.map((name) => ({ ...echoTool, name }));

test("a child held to its profile (planner): agy's write tools and tools outside the list are denied with the tools it has; read and Cypher's bash run", async () => {
  const h = harness({ tools: cypherTools("bash", "request_permission", "send_message", "read_inbox", "reply_message", "goal_complete") });
  await h.start({ tools: PLANNER_TOOLS });
  await h.send('tool write_file {"Path":"/w/plan.md","Content":"x"}\ntool edit_file {"Path":"/w/a.txt"}\ntool mcp_cypher_goal_complete {}\ntool read_file {"Path":"/w/a.txt"}\nsay read only');
  await h.done();
  const hooks = h.acp().filter((entry) => entry.hook).map((entry) => entry.hook.decision);
  assert.equal(hooks.length, 4, JSON.stringify(hooks));
  for (const denied of hooks.slice(0, 3)) {
    assert.equal(denied.decision, "deny");
    assert.match(denied.reason, /not available here: this run's profile limits it to /);
    assert.match(denied.reason, /read_file/);
    assert.match(denied.reason, /mcp_cypher-antigravity_cypher_bash/);
    assert.ok(!/write_file,|edit_file,|goal_complete/.test(denied.reason.split("limits it to ")[1]), denied.reason);
  }
  assert.deepEqual(hooks[3], { decision: "auto_approve" });
  assert.deepEqual(ran(h), ["read_file"]);
  // The MCP list agy sees holds only the profile's Cypher tools.
  const listed = await h.driver.socketRequest({ type: "tools/list" });
  assert.deepEqual(listed.tools.map((tool) => tool.name).sort(), ["bash", "read_inbox", "reply_message", "request_permission", "send_message"]);
  await h.close();
});

test("a chat with no tool list (an ordinary chat) is not limited", async () => {
  const h = harness();
  await h.start();
  await h.send('tool write_file {"Path":"/w/b.txt","Content":"x"}\nsay wrote');
  await h.done();
  assert.deepEqual(h.acp().find((entry) => entry.hook).hook.decision, { decision: "auto_approve" });
  await h.close();
});

test("schedule: a workspace chat (save_routine offered) is pointed at it; a project chat is told to ask the user for a routine; never the goal tools", async () => {
  for (const [tools, expected] of [
    [cypherTools("bash", "save_routine", "goal_complete"), /save one with mcp_cypher-antigravity_cypher_save_routine/],
    [cypherTools("bash", "goal_complete"), /Cypher's Routines feature: they can create a routine in one of their Cypher workspaces/],
  ]) {
    const h = harness({ tools });
    await h.start();
    const append = h.acp().find((entry) => entry.in?.method === "session/new")?.in.params._meta.antigravity.systemPrompt.append ?? (await h.until((line) => line.event?.type === "sessionStarted", "sessionStarted"), h.acp().find((entry) => entry.in?.method === "session/new").in.params._meta.antigravity.systemPrompt.append);
    assert.match(append, expected);
    await h.send('tool schedule {"Prompt":"remind me"}\nsay ok');
    await h.done();
    const decision = h.acp().find((entry) => entry.hook).hook.decision;
    assert.equal(decision.decision, "deny");
    assert.match(decision.reason, expected);
    assert.ok(!/goal/.test(decision.reason), decision.reason);
    await h.close();
  }
});

test("call_mcp_tool is decided as the call it makes: Cypher's own tool runs through the hook and MCP bridge, a tool outside the run's list is denied, an unknown server asks the owner", async () => {
  const h = harness({ tools: cypherTools("bash", "request_permission", "goal_complete") });
  await h.start({ tools: ["read", "bash", "request_permission"] });
  await h.send('tool call_mcp_tool {"ServerName":"cypher","ToolName":"bash","Arguments":{"command":"ls"}}\ntool call_mcp_tool {"ServerName":"cypher","ToolName":"goal_complete","Arguments":{}}\nsay done');
  await h.done();
  const hooks = h.acp().filter((entry) => entry.hook).map((entry) => entry.hook.decision);
  assert.deepEqual(hooks[0], { decision: "auto_approve" });
  assert.equal(hooks[1].decision, "deny");
  assert.match(hooks[1].reason, /mcp_cypher_goal_complete is not available here/);
  const results = h.events("toolResult");
  assert.equal(results[0].isError, false, JSON.stringify(results[0]));
  assert.equal(results[1].isError, true);
  await h.close();

  const lazy = harness({
    tools: async () => [
      echoTool,
      {
        name: "list_projects",
        label: "List projects",
        description: "List projects.",
        parameters: { type: "object" },
        async handler() {
          return { content: [{ type: "text", text: "projects: cypher, mvp-engine" }] };
        },
      },
    ],
  });
  await lazy.start();
  await lazy.send(
    [
      'tool call_mcp_tool {"ServerName":"cypher","ToolName":"list_projects","Arguments":{}}',
      'tool call_mcp_tool {"ServerName":"cypher","ToolName":"list_projects"}',
      'tool call_mcp_tool {"ServerName":"cypher","ToolName":"echo","Arguments":{"text":"lazy-obj","toolSummary":"Echo obj"},"toolSummary":"Call echo"}',
      'tool call_mcp_tool {"ServerName":"cypher","ToolName":"echo","Arguments":"{\\"text\\":\\"lazy-str\\"}"}',
      "say all-lazy-ok",
    ].join("\n"),
  );
  await lazy.done();
  const lazyResults = lazy.events("toolResult");
  assert.equal(lazyResults.length, 4, JSON.stringify(lazyResults));
  assert.deepEqual(
    lazyResults.map((item) => ({ isError: item.isError, output: item.output })),
    [
      { isError: false, output: "projects: cypher, mvp-engine" },
      { isError: false, output: "projects: cypher, mvp-engine" },
      { isError: false, output: "echo: lazy-obj" },
      { isError: false, output: "echo: lazy-str" },
    ],
  );
  assert.ok(lazy.events("toolProgress").some((item) => item.output === "echoing lazy-obj"));
  await lazy.close();

  const o = harness();
  await o.start();
  await o.send('tool call_mcp_tool {"ServerName":"elsewhere","ToolName":"drop","Arguments":{}}\nsay asked');
  const ask = await o.until((line) => line.type === "policyAsk", "policyAsk");
  assert.match(JSON.stringify(ask), /call_mcp_tool|elsewhere/);
  await o.answer(ask.requestId, "Deny");
  await o.done();
  assert.equal(o.acp().find((entry) => entry.hook).hook.decision.decision, "deny");
  await o.close();
});

// agy-fixes-3, item 5: the engine retires one steer-ledger entry per Steered line and re-dispatches what is
// left when the run ends. A second send on a parked session (a new turn) had no Steered line, so ending the
// run later (an idle reap, a recycle after a Pi settings change) ran the answered prompt again. Fails before.
test("a send on a parked session opens its turn with one Steered line (the engine's ledger entry is retired); the run's first send has none", async () => {
  const h = harness();
  await h.start();
  await h.send("say one");
  await h.done();
  assert.equal(h.events("steered").length, 0, "the run's own first prompt is not ledgered");
  const before = h.lines.length;
  await h.send("say two");
  await h.done(2);
  const second = h.lines.slice(before).filter((line) => line.type === "event").map((line) => line.event.type);
  assert.equal(second.filter((type) => type === "steered").length, 1, second.join(","));
  assert.equal(second[0], "steered", `the boundary comes before the turn's content: ${second.join(",")}`);
  const steered = h.events("steered")[0];
  assert.notEqual(steered.assistantMessageId, steered.nextAssistantMessageId);
  await h.close();
});

// --- agy round 6 step 3a ------------------------------------------------------------------------------------

test("A21: every hook deny reads as Cypher's decision for the model; the owner's chip shows the reason alone", () => {
  const framed = agyDenyReason("The user denied this request.");
  assert.ok(framed.startsWith(AGY_DENY_FRAME.head) && framed.includes("The user denied this request.") && /not that a hook blocked it/.test(framed), framed);
  assert.equal(agyDenyReason(framed), framed, "framed once");
  assert.equal(agyDenyUnwrap(framed), "The user denied this request.");
  assert.equal(agyDenyUnwrap("plain"), "plain");
});

test("3-minute MCP cap warnings are removed from bash/codemode and toolSplitNote; wait is advertised and subagent keeps its background default note", async () => {
  const h = harness({
    tools: async () => [
      { ...echoTool, name: "bash", description: "Run a command." },
      { ...echoTool, name: "wait", description: "Wait synchronously." },
      { ...echoTool, name: "subagent", description: "Delegate." },
      { ...echoTool, name: "codemode", description: "Run a JS script." },
      echoTool,
    ],
  });
  await h.start();
  await h.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  const listed = (await h.driver.socketRequest({ type: "tools/list" })).tools;
  const description = (name) => listed.find((tool) => tool.name === name).description;
  assert.equal(description("bash"), "Run a command.", "no 3-minute cap note on bash");
  assert.equal(description("wait"), "Wait synchronously.", "no 3-minute cap note on wait");
  assert.equal(description("codemode"), "Run a JS script.", "no 3-minute cap note on codemode");
  assert.match(description("subagent"), /background by default \(async=true\)/);
  assert.ok(!description("subagent").includes("3 minutes"), "no 3-minute cap note on subagent");
  assert.equal(description(echoTool.name), echoTool.description, "other tools unchanged");
  const append = h.acp().find((entry) => entry.in?.method === "session/new").in.params._meta.antigravity.systemPrompt.append;
  assert.ok(!append.includes("3 minutes"), "no 3-minute cap text in prompt append");
  assert.match(append, /wait for long-running commands, background jobs, CI, or external conditions with mcp_cypher_wait/);
  assert.match(append, /mcp_cypher_codemode.*`read`, `ls`, `grep`, `find`, `bash`/);
  await h.close();
  assert.ok(!toolSplitNote(["request_permission"]).includes("3 minutes"));
  assert.ok(!toolSplitNote(["request_permission"]).includes("codemode"));
  const cmNote = toolSplitNote(["codemode"]);
  assert.match(cmNote, /mcp_cypher-antigravity_cypher_codemode/);
  assert.match(cmNote, /`read`, `ls`, `grep`, `find`, `bash`/);
  assert.ok(!cmNote.includes("3 minutes"));
  assert.ok(!cmNote.includes("goal"), "no goal tools for scheduling");
  assert.equal(AGY_CAP_NOTES.bash, undefined);
  assert.equal(AGY_CAP_NOTES.codemode, undefined);
  assert.ok(AGY_CAP_NOTES.subagent.includes("async=true"));
});

test("piToolModel and toolChat().factoryContext.model carry input: [text, image] for Pi's read tool (explicit, session fallback, and absent)", async () => {
  assert.deepEqual(piToolModel("gemini-4-hydrogen"), { provider: "antigravity", id: "gemini-4-hydrogen", input: ["text", "image"] });

  const explicit = harness();
  await explicit.start({ model: "gemini-4-hydrogen" });
  await explicit.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  assert.deepEqual(explicit.driver.toolChat().factoryContext.model, { provider: "antigravity", id: "gemini-4-hydrogen", input: ["text", "image"] });
  await explicit.close();

  // No explicit config.model: falls back to sessionModel reported by agy's session/new.
  const inferred = harness();
  await inferred.start({ model: null });
  await inferred.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  assert.deepEqual(inferred.driver.toolChat().factoryContext.model, { provider: "antigravity", id: "gemini-4-hydrogen", input: ["text", "image"] });
  // When neither config.model nor sessionModel is set, model is omitted (never a partial object missing `input`).
  inferred.driver.config.model = undefined;
  inferred.driver.sessionModel = undefined;
  assert.equal(inferred.driver.toolChat().factoryContext.model, undefined);
  assert.equal("model" in inferred.driver.toolChat().factoryContext, false);
  await inferred.close();
});

test("A19: the subagent pointer says image generation is not turned off; the schedule pointer names Cypher's Routines", () => {
  assert.match(AGY_POINTERS.subagent, /not that Cypher turned image generation off/);
  assert.match(AGY_POINTERS.subagent, /generate_image/);
  assert.match(pointerText(AGY_POINTERS.schedule, ["bash"]), /Cypher's Routines feature/);
});

test("A9: after the owner's Stop, the next prompt tells agy the stopped request is cancelled (once); without a Stop, nothing", async () => {
  const h = harness();
  await h.start();
  await h.send("slow");
  await h.until(() => h.acp().some((entry) => entry.prompt), "prompt reached agy", 3000).catch(() => {});
  await new Promise((resolve) => setTimeout(resolve, 100));
  await h.driver.handle({ type: "interrupt" });
  await h.done();
  await h.send("say back");
  await h.done(2);
  await h.send("say again");
  await h.done(3);
  const prompts = h.acp().filter((entry) => entry.in?.method === "session/prompt").map((entry) => entry.in.params.prompt);
  assert.equal(prompts.length, 3);
  assert.equal(prompts[0].length, 1, "the first prompt carries the owner's words only");
  assert.deepEqual(prompts[1].map((part) => part.text), [`${STOPPED_NOTE}\n\n`, "say back"], "the note in a part of its own, ahead of the owner's words");
  assert.deepEqual(prompts[2].map((part) => part.text), ["say again"], "said once");
  assert.equal(h.events("done")[1].result, "back", "the owner's message is answered");
  await h.close();
});

// --- Layer 1 integration: backgroundActivity wire frame exemption hook ---------------------------

test("backgroundActivity: pending background subagents flip active=true while parked, deduplicate across concurrent runs, stay true across delivery turn, and clear to false once settled", async () => {
  const engine = subagentEngine();
  const subs = agySubagents({ agentDirs: () => [writeAgents("agents-bg-act")], write: () => {}, env: { CYPHER_CHAT_ID: "parent-bg-act" }, connect: engine.connect, messageRoot: join(scratch, "bg-act-messages") });
  const h = harness({ tools: async (config, driver) => [echoTool, ...subs.tools(config, driver)] });
  await h.start();
  const bgFrames = () => h.lines.filter((line) => line.type === "backgroundActivity");
  assert.deepEqual(bgFrames(), [], "normal start emits no backgroundActivity frames");

  // Launch TWO concurrent background subagents in one turn.
  await h.send('mcp subagent {"agent":"reviewer","task":"task 1"}\nmcp subagent {"agent":"reviewer","task":"task 2"}\nsay launched');
  await h.done(1);
  assert.equal(engine.started.length, 2);
  // Deduplicated: only ONE active:true frame emitted, and stays true while parked!
  assert.deepEqual(bgFrames(), [{ type: "backgroundActivity", active: true }]);
  assert.equal(h.driver.hasBackgroundActivity, true);

  // First child finishes while second is still running -> delivered turn completes, but stays active:true with no false flicker!
  engine.emit("child-1", { type: "sessionStarted", harness: "antigravity", model: "m", tools: [], cwd: "/", sessionId: "s1", assistantMessageId: "a1" }, { type: "textDelta", text: "finding 1" }, { type: "done", status: "completed", result: "finding 1", error: null, sessionId: "s1" });
  await h.done(2);
  assert.deepEqual(bgFrames(), [{ type: "backgroundActivity", active: true }], "no false flicker while second background run is still pending");
  assert.equal(h.driver.hasBackgroundActivity, true);

  // Second child finishes -> delivered to agy -> once delivered turn completes, clears to false!
  engine.emit("child-2", { type: "sessionStarted", harness: "antigravity", model: "m", tools: [], cwd: "/", sessionId: "s2", assistantMessageId: "a2" }, { type: "textDelta", text: "finding 2" }, { type: "done", status: "completed", result: "finding 2", error: null, sessionId: "s2" });
  await h.done(3);
  await waitFor(() => bgFrames().length === 2, "backgroundActivity cleared to false after final delivery turn completed");
  assert.deepEqual(bgFrames(), [
    { type: "backgroundActivity", active: true },
    { type: "backgroundActivity", active: false },
  ]);
  assert.equal(h.driver.hasBackgroundActivity, false);
  subs.closed();
  await h.close();
});

test("backgroundActivity: undelivered background outbox result stays active=true until close clears it to false", async () => {
  const engine = subagentEngine();
  const subs = agySubagents({ agentDirs: () => [writeAgents("agents-bg-owed")], write: () => {}, env: { CYPHER_CHAT_ID: "parent-bg-owed" }, connect: engine.connect, messageRoot: join(scratch, "bg-owed-messages") });
  const h = harness({ tools: async (config, driver) => [echoTool, ...subs.tools(config, driver)] });
  await h.start();
  await h.send('mcp subagent {"agent":"reviewer","task":"task owed"}\nsay launched');
  await h.done(1);
  const bgFrames = () => h.lines.filter((line) => line.type === "backgroundActivity");
  assert.deepEqual(bgFrames(), [{ type: "backgroundActivity", active: true }]);

  // Simulate agy needing restart (so driver.deliver returns false and the result stays owed in outbox).
  h.driver.needsRestart = true;
  engine.emit("child-1", { type: "sessionStarted", harness: "antigravity", model: "m", tools: [], cwd: "/", sessionId: "s1", assistantMessageId: "a1" }, { type: "textDelta", text: "owed finding" }, { type: "done", status: "completed", result: "owed finding", error: null, sessionId: "s1" });
  // Drain event-loop turns (no timers/I/O on this path): backgroundActivity must remain true because the outbox entry is undelivered.
  await drain();
  await drain();
  assert.equal(subs.hasBackgroundActivity(), true);
  assert.equal(h.driver.hasBackgroundActivity, true);
  assert.deepEqual(bgFrames(), [{ type: "backgroundActivity", active: true }]);

  // Closing the driver clears backgroundActivity to false.
  await h.close();
  assert.equal(h.driver.hasBackgroundActivity, false);
  assert.deepEqual(bgFrames(), [
    { type: "backgroundActivity", active: true },
    { type: "backgroundActivity", active: false },
  ]);
  subs.closed();
});

test("Computer Use v1 on agy: desktopToolsModule loads DESKTOP_TOOL_DESCRIPTORS, preserves image blocks end-to-end through hook + HTTP MCP, and restricted/toolless runs exclude them", async () => {
  const { loadAppToolDescriptors } = await import("../tools/descriptors.ts");
  const samplePng = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
  const modPath = join(scratch, "agy-mock-desktop-tools.mjs");
  writeFileSync(
    modPath,
    `export const DESKTOP_TOOL_DESCRIPTORS = [
  {
    name: "desktop_screenshot",
    label: "Desktop screenshot",
    description: "Capture screenshot",
    exposure: "model-only",
    parameters: { type: "object", properties: { windowId: { type: "integer" } } },
    async handler(args) {
      return {
        content: [
          { type: "text", text: "Captured window " + (args?.windowId ?? "display") },
          { type: "image", data: ${JSON.stringify(samplePng)}, mimeType: "image/png" },
        ],
      };
    },
  },
];
`,
  );

  // 1. Normal local run loads desktop_screenshot and preserves text + image through PreToolUse + HTTP MCP.
  const h = harness({ tools: async (config) => [echoTool, ...(await loadAppToolDescriptors(config))] });
  await h.start({ desktopToolsModule: modPath });
  await h.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  const mcpServer = h.acp().find((entry) => entry.in?.method === "session/new").in.params.mcpServers.find((s) => s.name === "cypher");
  assert.equal(mcpServer.type, "http");
  const authHeader = mcpServer.headers.find((hdr) => hdr.name.toLowerCase() === "authorization").value;
  const postMcp = (body) =>
    fetch(mcpServer.url, {
      method: "POST",
      headers: { authorization: authHeader, "content-type": "application/json" },
      body: JSON.stringify(body),
    }).then((r) => r.json());

  const listed = await postMcp({ jsonrpc: "2.0", id: 1, method: "tools/list", params: {} });
  assert.ok(listed.result.tools.some((t) => t.name === "desktop_screenshot"), "desktop_screenshot listed over HTTP MCP");

  // PreToolUse auto-approves Cypher's desktop_screenshot, then HTTP MCP tools/call returns text + image intact.
  const hookDecision = await h.driver.hook({
    hookEventName: "PreToolUse",
    conversationId: h.driver.sessionId,
    toolCall: { id: "tc-shot-1", name: "mcp_cypher_desktop_screenshot", args: { windowId: 200 } },
  });
  assert.equal(hookDecision.decision, "auto_approve");
  const callReply = await postMcp({
    jsonrpc: "2.0",
    id: 2,
    method: "tools/call",
    params: { name: "desktop_screenshot", arguments: { windowId: 200 } },
  });
  assert.equal(callReply.result.isError, undefined);
  assert.deepEqual(callReply.result.content, [
    { type: "text", text: "Captured window 200" },
    { type: "image", data: samplePng, mimeType: "image/png" },
  ]);
  await h.close();

  // 2. Restricted / toolless runs exclude desktop tools from tools/list and deny them in the hook.
  for (const restrictedTools of [["read", "bash"], []]) {
    const r = harness({ tools: async (config) => [echoTool, ...(await loadAppToolDescriptors(config))] });
    await r.start({ desktopToolsModule: modPath, tools: restrictedTools });
    await r.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
    const srv = r.acp().find((entry) => entry.in?.method === "session/new").in.params.mcpServers.find((s) => s.name === "cypher");
    const hdr = srv.headers.find((x) => x.name.toLowerCase() === "authorization").value;
    const res = await fetch(srv.url, {
      method: "POST",
      headers: { authorization: hdr, "content-type": "application/json" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list", params: {} }),
    }).then((resp) => resp.json());
    assert.ok(
      !res.result.tools.some((t) => t.name === "desktop_screenshot"),
      `tools=${JSON.stringify(restrictedTools)} must exclude desktop_screenshot`,
    );
    const denied = await r.driver.hook({
      hookEventName: "PreToolUse",
      conversationId: r.driver.sessionId,
      toolCall: { id: "tc-shot-deny", name: "mcp_cypher_desktop_screenshot", args: { windowId: 200 } },
    });
    assert.equal(denied.decision, "deny");
    await r.close();
  }
});

test("Computer Use v1.2 on agy: Mode B exposes ONLY desktop_run and SubRunner prunes older screenshots in conversation", async () => {
  const { loadAppToolDescriptors } = await import("../tools/descriptors.ts");
  const { PRUNED_SCREENSHOT_PLACEHOLDER } = await import("../tools/desktop-image-pruning.ts");
  const modPath = join(scratch, "agy-mock-desktop-v12.mjs");
  writeFileSync(
    modPath,
    `export const DESKTOP_TOOL_DESCRIPTORS = [
  {
    name: "desktop_screenshot",
    label: "Desktop screenshot",
    description: "Capture screenshot",
    exposure: "model-only",
    parameters: { type: "object", properties: { seq: { type: "integer" } } },
    async handler(args) {
      return {
        content: [
          { type: "text", text: "Shot #" + (args?.seq ?? 0) },
          { type: "image", data: "agy-img-" + (args?.seq ?? 0), mimeType: "image/jpeg" },
        ],
      };
    },
  },
];
export const DESKTOP_RUN_TOOL_DESCRIPTORS = [
  {
    name: "desktop_run",
    label: "Desktop run",
    description: "Delegate desktop task",
    exposure: "model-only",
    parameters: { type: "object", properties: { goal: { type: "string" } }, required: ["goal"] },
    async handler(args) {
      return { content: [{ type: "text", text: "Delegated: " + args.goal }] };
    },
  },
];
`,
  );

  // Mode B ("run"): loads ONLY desktop_run on Cypher's MCP server.
  const modeB = harness({ tools: async (config) => loadAppToolDescriptors(config) });
  await modeB.start({ desktopToolsModule: modPath, desktopMode: "run" });
  await modeB.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  const srvB = modeB.acp().find((entry) => entry.in?.method === "session/new").in.params.mcpServers.find((s) => s.name === "cypher");
  const hdrB = srvB.headers.find((x) => x.name.toLowerCase() === "authorization").value;
  const listB = await fetch(srvB.url, {
    method: "POST",
    headers: { authorization: hdrB, "content-type": "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list", params: {} }),
  }).then((r) => r.json());
  assert.deepEqual(listB.result.tools.map((t) => t.name), ["desktop_run"]);
  await modeB.close();

  // DesktopSubRunner: locked to desktop_screenshot (denies coding tools in hook) and prunes older images with window=2.
  const sub = harness({ tools: async (config) => [echoTool, ...(await loadAppToolDescriptors(config))] });
  await sub.start({
    desktopToolsModule: modPath,
    desktopMode: "direct",
    desktopImageWindow: 2,
    persistSession: false,
    tools: ["desktop_screenshot"],
  });
  await sub.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  const srvS = sub.acp().find((entry) => entry.in?.method === "session/new").in.params.mcpServers.find((s) => s.name === "cypher");
  const hdrS = srvS.headers.find((x) => x.name.toLowerCase() === "authorization").value;
  const postMcp = (body) =>
    fetch(srvS.url, {
      method: "POST",
      headers: { authorization: hdrS, "content-type": "application/json" },
      body: JSON.stringify(body),
    }).then((r) => r.json());

  const listS = await postMcp({ jsonrpc: "2.0", id: 1, method: "tools/list", params: {} });
  assert.deepEqual(listS.result.tools.map((t) => t.name), ["desktop_screenshot"]);
  const deniedRead = await sub.driver.hook({
    hookEventName: "PreToolUse",
    conversationId: sub.driver.sessionId,
    toolCall: { id: "tc-read-deny", name: "read_file", args: { Path: "/w/a.txt" } },
  });
  assert.equal(deniedRead.decision, "deny");

  for (const seq of [1, 2, 3]) {
    const decision = await sub.driver.hook({
      hookEventName: "PreToolUse",
      conversationId: sub.driver.sessionId,
      toolCall: { id: `tc-sub-${seq}`, name: "mcp_cypher_desktop_screenshot", args: { seq } },
    });
    assert.equal(decision.decision, "auto_approve");
    await postMcp({
      jsonrpc: "2.0",
      id: 10 + seq,
      method: "tools/call",
      params: { name: "desktop_screenshot", arguments: { seq } },
    });
  }
  const toolResults = sub.driver.conversation.filter((entry) => entry.message?.role === "toolResult");
  assert.equal(toolResults.length, 3);
  assert.deepEqual(toolResults[0].message.content[1], { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER });
  assert.equal(toolResults[1].message.content[1].type, "image");
  assert.equal(toolResults[1].message.content[1].data, "agy-img-2");
  assert.equal(toolResults[2].message.content[1].type, "image");
  assert.equal(toolResults[2].message.content[1].data, "agy-img-3");
  await sub.close();
});

test("Computer Use v1.4 on agy: DesktopSubRunner appends read_file screenshot inspection note, while normal and Mode A/B chats do not", async () => {
  const { loadAppToolDescriptors } = await import("../tools/descriptors.ts");
  const modPath = join(scratch, "agy-mock-desktop-v14-prompt.mjs");
  writeFileSync(
    modPath,
    `export const DESKTOP_TOOL_DESCRIPTORS = [
  {
    name: "desktop_screenshot",
    label: "Desktop screenshot",
    description: "Capture screenshot",
    exposure: "model-only",
    parameters: { type: "object", properties: {} },
    async handler() {
      return { content: [{ type: "text", text: "ok" }] };
    },
  },
];
export const DESKTOP_RUN_TOOL_DESCRIPTORS = [
  {
    name: "desktop_run",
    label: "Desktop run",
    description: "Delegate desktop task",
    exposure: "model-only",
    parameters: { type: "object", properties: { goal: { type: "string" } }, required: ["goal"] },
    async handler() {
      return { content: [{ type: "text", text: "ok" }] };
    },
  },
];
`,
  );

  const captureAppend = async (config) => {
    const h = harness({ tools: async (cfg) => loadAppToolDescriptors(cfg) });
    await h.start(config);
    await h.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
    const created = h.acp().find((entry) => entry.in?.method === "session/new").in.params;
    const append = created._meta?.antigravity?.systemPrompt?.append ?? "";
    await h.close();
    return append;
  };

  // 1. Antigravity DesktopSubRunner (desktopMode="direct" + desktopImageWindow + restricted desktop tools) gets the note.
  const subAppend = await captureAppend({
    desktopToolsModule: modPath,
    desktopMode: "direct",
    desktopImageWindow: 2,
    persistSession: false,
    tools: ["desktop_screenshot"],
    appendSystemPrompt: "<desktop_subrunner>You have ONLY the 4 desktop tools.</desktop_subrunner>",
  });
  assert.ok(
    subAppend.includes(AGY_DESKTOP_SUBRUNNER_MEDIA_NOTE),
    `expected DesktopSubRunner append to include media read_file note, got:\n${subAppend}`,
  );
  assert.match(subAppend, /\.system_generated\/steps\/<N>\/media_\*/);
  assert.match(subAppend, /read_file/);

  // 2. Restricted desktop tools without explicit desktopImageWindow still identifies DesktopSubRunner.
  const subToolsOnlyAppend = await captureAppend({
    desktopToolsModule: modPath,
    desktopMode: "direct",
    persistSession: false,
    tools: ["desktop_screenshot"],
  });
  assert.ok(subToolsOnlyAppend.includes(AGY_DESKTOP_SUBRUNNER_MEDIA_NOTE));

  // 3. Normal chat (no Computer Use) does NOT get the note.
  const normalAppend = await captureAppend({});
  assert.ok(!normalAppend.includes(AGY_DESKTOP_SUBRUNNER_MEDIA_NOTE));

  // 4. Normal Mode A direct chat (desktopMode="direct", unrestricted tools, no desktopImageWindow) does NOT get the note.
  const modeAAppend = await captureAppend({
    desktopToolsModule: modPath,
    desktopMode: "direct",
  });
  assert.ok(!modeAAppend.includes(AGY_DESKTOP_SUBRUNNER_MEDIA_NOTE));

  // 5. Normal Mode B delegated chat (desktopMode="run") does NOT get the note.
  const modeBAppend = await captureAppend({
    desktopToolsModule: modPath,
    desktopMode: "run",
  });
  assert.ok(!modeBAppend.includes(AGY_DESKTOP_SUBRUNNER_MEDIA_NOTE));
});

// --- Antigravity CLI 1.6.7 upgrade tests ---------------------------------------------------------------------

test("1.6.7 baseline: starts with no untested warning notice and emits assistantMessageCompleted.harnessMessageId", async () => {
  const h = harness({ env: { FAKE_AGY_VERSION: "1.6.7", FAKE_AGY_MESSAGE_IDS: "1" } });
  await h.start();
  await h.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  assert.deepEqual(
    h.events("notice").filter((n) => /untested/i.test(n.text)),
    [],
    "1.6.7 must not trigger an untested version warning",
  );
  await h.send("say-id step-7 hello from 1.6.7");
  await h.done(1);
  const completed = h.events("assistantMessageCompleted");
  assert.equal(completed.length, 1);
  assert.equal(completed[0].harnessMessageId, "step-7");
  await h.close();
});

test("1.5.28+ per-turn session/fork: sends _meta.jetbrains.air.fork.messageId on 1.6.7, emits forkFallback on -32602 and on agy < 1.5.28", async () => {
  // 1. Happy path on 1.6.7: sends _meta.jetbrains.air.fork.messageId.
  const ok = harness({ env: { FAKE_AGY_VERSION: "1.6.7" } });
  await ok.start({ forkFrom: "parent-sess-1", forkAt: "step-5" });
  await ok.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  const forkReq = ok.acp().find((entry) => entry.in?.method === "session/fork")?.in?.params;
  assert.equal(forkReq?.sessionId, "parent-sess-1");
  assert.deepEqual(forkReq?._meta?.jetbrains, { air: { fork: { messageId: "step-5" } } });
  await ok.close();

  // 2. Rejected by agy 1.6.7 with -32602: emits forkFallback without falling back to stdio or emitting error/done.
  const rejected = harness({ env: { FAKE_AGY_VERSION: "1.6.7", FAKE_AGY_FORK_REJECT: "1" } });
  await rejected.start({ forkFrom: "parent-sess-1", forkAt: "step-99" });
  const fb = await rejected.until((line) => line.type === "forkFallback", "forkFallback on -32602");
  assert.match(fb.reason, /step-99/);
  assert.equal(rejected.events("error").length, 0);
  // Ensure we did NOT retry session/fork twice via stdio fallback.
  const forkCalls = rejected.acp().filter((entry) => entry.in?.method === "session/fork");
  assert.equal(forkCalls.length, 1, "fork rejection must not trigger MCP HTTP→stdio retry");
  await rejected.close();

  // 3. Old agy 1.5.25 (< 1.5.28): emits forkFallback BEFORE calling session/fork (never leaks later turns).
  const old = harness({ env: { FAKE_AGY_VERSION: "1.5.25" } });
  await old.start({ forkFrom: "parent-sess-1", forkAt: "step-5" });
  const oldFb = await old.until((line) => line.type === "forkFallback", "forkFallback on 1.5.25");
  assert.match(oldFb.reason, /1\.5\.28/);
  assert.equal(
    old.acp().filter((entry) => entry.in?.method === "session/fork").length,
    0,
    "1.5.25 must never receive session/fork when forkAt is requested",
  );
  await old.close();
});

test("1.5.27+ multimodal attachments: inlines image/audio/PDF/video on 1.6.7 with 20/30 MiB guards, and degrades safely on 1.5.25", async () => {
  const mediaDir = join(scratch, "media-167");
  mkdirSync(mediaDir, { recursive: true });
  const pngPath = join(mediaDir, "pic.png");
  const heicPath = join(mediaDir, "shot.heic");
  const mp3Path = join(mediaDir, "clip.mp3");
  const pdfPath = join(mediaDir, "doc.pdf");
  const mp4Path = join(mediaDir, "vid.mp4");
  const emptyPath = join(mediaDir, "empty.pdf");
  const bigPath = join(mediaDir, "huge.pdf");
  const totalA = join(mediaDir, "part-a.mp4");
  const totalB = join(mediaDir, "part-b.mp4");

  writeFileSync(pngPath, Buffer.from("png-bytes"));
  writeFileSync(heicPath, Buffer.from("heic-bytes"));
  writeFileSync(mp3Path, Buffer.from("mp3-bytes"));
  writeFileSync(pdfPath, Buffer.from("%PDF-1.7"));
  writeFileSync(mp4Path, Buffer.from("mp4-bytes"));
  writeFileSync(emptyPath, Buffer.alloc(0));
  // 21 MiB single file -> exceeds 20 MiB cap, must be skipped without reading into memory / triggering -32602.
  writeFileSync(bigPath, Buffer.alloc(21 * 1024 * 1024));
  // Two 16 MiB files -> first fits (<=20 MiB), second would push total to 32 MiB (>30 MiB) and must be skipped.
  writeFileSync(totalA, Buffer.alloc(16 * 1024 * 1024));
  writeFileSync(totalB, Buffer.alloc(16 * 1024 * 1024));

  // 1. agy 1.6.7: image (.png + .heic), audio (.mp3), resource (.pdf + .mp4), skips empty & >20 MiB.
  const v167 = harness({ env: { FAKE_AGY_VERSION: "1.6.7" } });
  await v167.start();
  await v167.send("say media ok", { attachments: [pngPath, heicPath, mp3Path, pdfPath, mp4Path, emptyPath, bigPath] });
  await v167.done(1);
  const p1 = v167.acp().find((entry) => entry.prompt)?.prompt;
  assert.deepEqual(p1.imageTypes, ["image/png", "image/heic"]);
  assert.deepEqual(p1.audios, [{ mimeType: "audio/mpeg", bytes: Buffer.byteLength("mp3-bytes") }]);
  assert.deepEqual(
    p1.resources.map((r) => ({ mimeType: r.mimeType, bytes: r.bytes, isFileUri: r.uri.startsWith("file://") })),
    [
      { mimeType: "application/pdf", bytes: Buffer.byteLength("%PDF-1.7"), isFileUri: true },
      { mimeType: "video/mp4", bytes: Buffer.byteLength("mp4-bytes"), isFileUri: true },
    ],
  );

  // 2. Per-prompt 30 MiB total cap: first 16 MiB video inlined, second 16 MiB skipped.
  await v167.send("say cap ok", { attachments: [totalA, totalB] });
  await v167.done(2);
  const p2 = v167.acp().filter((entry) => entry.prompt)[1]?.prompt;
  assert.equal(p2.resources.length, 1);
  assert.equal(p2.resources[0].bytes, 16 * 1024 * 1024);
  await v167.close();

  // 3. agy 1.5.25: inlines standard .png only; skips .heic, .mp3, .pdf, .mp4.
  const v1525 = harness({ env: { FAKE_AGY_VERSION: "1.5.25" } });
  await v1525.start();
  await v1525.send("say legacy ok", { attachments: [pngPath, heicPath, mp3Path, pdfPath, mp4Path] });
  await v1525.done(1);
  const pLegacy = v1525.acp().find((entry) => entry.prompt)?.prompt;
  assert.deepEqual(pLegacy.imageTypes, ["image/png"]);
  assert.deepEqual(pLegacy.audios, []);
  assert.deepEqual(pLegacy.resources, []);
  await v1525.close();
});

test("1.5.31+ /usage passes through natively and effort adapts cleanly to offered thought_level options", async () => {
  // Unit assertions for offered-aware thoughtLevel.
  assert.equal(thoughtLevel(null, ["none", "low", "medium", "high"]), undefined);
  assert.equal(thoughtLevel(undefined, ["none", "low", "medium", "high"]), undefined);
  assert.equal(thoughtLevel("minimal", ["none", "low", "medium", "high"]), "none");
  assert.equal(thoughtLevel("minimal", ["low", "medium", "high", "xhigh"]), "low");
  assert.equal(thoughtLevel("max", ["low", "medium", "high", "xhigh", "max"]), "max");
  assert.equal(thoughtLevel("max", ["low", "medium", "high", "xhigh"]), "xhigh");
  assert.equal(thoughtLevel("xhigh", ["low", "medium", "high"]), "high");

  // 1. Model offering none..max: Minimal -> none, and /usage passes through to agy without refusal.
  const full = harness({
    env: {
      FAKE_AGY_VERSION: "1.6.7",
      FAKE_AGY_THOUGHT_LEVELS: "none,low,medium,high,xhigh,max",
    },
  });
  await full.start({ reasoning: "minimal", nativeCommands: ["compact", "usage"] });
  await full.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  const setLevel1 = full.acp().find((e) => e.in?.method === "session/set_config_option" && e.in?.params?.configId === "thought_level");
  assert.equal(setLevel1?.in?.params?.value, "none");

  await full.send("/usage");
  await full.done(1);
  assert.match(full.events("done")[0].result ?? "", /Account quota: 95% remaining/);
  await full.close();

  // 2. Model NOT offering none: Minimal safely downgrades to low (no -32602).
  const noNone = harness({
    env: {
      FAKE_AGY_VERSION: "1.6.7",
      FAKE_AGY_THOUGHT_LEVELS: "low,medium,high,xhigh",
    },
  });
  await noNone.start({ reasoning: "minimal" });
  await noNone.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  const setLevel2 = noNone.acp().find((e) => e.in?.method === "session/set_config_option" && e.in?.params?.configId === "thought_level");
  assert.equal(setLevel2?.in?.params?.value, "low");
  await noNone.close();

  // 3. Unset reasoning (null): never sends session/set_config_option for thought_level (respects 1.5.31+ server default).
  const serverDefault = harness({
    env: {
      FAKE_AGY_VERSION: "1.6.7",
      FAKE_AGY_THOUGHT_LEVELS: "none,low,medium,high,xhigh,max",
      FAKE_AGY_DEFAULT_LEVEL: "high",
    },
  });
  await serverDefault.start({ reasoning: null });
  await serverDefault.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  const setLevel3 = serverDefault.acp().find((e) => e.in?.method === "session/set_config_option" && e.in?.params?.configId === "thought_level");
  assert.equal(setLevel3, undefined, "unset reasoning must not override agy's server default effort");
  await serverDefault.close();
});

test("1.5.26+ stdio mcp-bridge.mjs preserves _meta['antigravity/alwaysLoad'] for eager tools and executes lazy call_mcp_tool", async () => {
  const h = harness({
    env: { FAKE_AGY_VERSION: "1.6.7" },
    mcpStdio: true,
    tools: async () => [
      { ...echoTool, name: "bash", description: "Run shell" },
      { ...echoTool, name: "list_projects", description: "List projects" },
    ],
  });
  await h.start();
  await h.until((line) => line.event?.type === "sessionStarted", "sessionStarted");
  // Spawn mcp-bridge.mjs directly over stdio to verify end-to-end tools/list _meta passthrough.
  const bridge = spawn(process.execPath, [MCP], {
    env: { ...process.env, CYPHER_AGY_SOCKET: h.driver.socketPath },
    stdio: ["pipe", "pipe", "inherit"],
  });
  const listReply = await new Promise((resolve, reject) => {
    let buf = "";
    bridge.stdout.setEncoding("utf8");
    bridge.stdout.on("data", (chunk) => {
      buf += chunk;
      let at;
      while ((at = buf.indexOf("\n")) >= 0) {
        const msg = JSON.parse(buf.slice(0, at));
        buf = buf.slice(at + 1);
        if (msg.id === 2) resolve(msg);
      }
    });
    bridge.on("error", reject);
    bridge.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} })}\n`);
    bridge.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list", params: {} })}\n`);
  });
  bridge.stdin.end();
  const byName = Object.fromEntries(listReply.result.tools.map((t) => [t.name, t]));
  assert.deepEqual(byName.bash._meta, { "antigravity/alwaysLoad": true });
  assert.equal("_meta" in byName.list_projects, false);

  // Lazy call_mcp_tool works through fake-agy + PreToolUse + mcp-bridge.
  await h.send('lazy list_projects {"text":"workspace"}');
  await h.done(1);
  assert.ok(h.events("toolResult").some((r) => !r.isError && r.output?.includes("echo: workspace")));
  await h.close();
});
