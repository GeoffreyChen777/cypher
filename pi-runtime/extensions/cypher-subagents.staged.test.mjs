// Pi's subagents on the shared Cypher tool (docs/design/runtimes.md §6.4, D5, §15.15), in the
// staged Runtime: in place of the deleted pi-agent-squad suites (prompt-options, permission-tool,
// model-options, and the squad half of cypher-host).
//
// - What Pi receives (tools, their schemas' bytes, commands, the prompt section, in a parent and
//   in a child chat) is what the patched pi-agent-squad 0.9.0 registered
//   (fixtures/pi-subagents-bf6e9d35.json, taken before it was deleted).
// - The delegation section through Pi's own prompt options (the prompt-options patch's cases).
// - A real Pi parent: the staged `bin/pi` in RPC mode (what the engine spawns) with the bundled
//   extension, a scripted model, and a fake engine (`CYPHER_ENGINE_CLIENT_MODULE`, the module the
//   engine hands every run): two subagents in parallel, a background result after the parent's
//   turn ended, the outbox across two Pi processes of one session, the inspector's board over RPC,
//   model options, and the commands.
//
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test <this file>
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { after, test } from "node:test";
import { pathToFileURL, fileURLToPath } from "node:url";
import { randomUUID } from "node:crypto";

import { snapshot } from "../tools/subagent-registrations.mjs";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");
const here = fileURLToPath(new URL(".", import.meta.url));
const EXTENSION = join(stage, "extensions", "cypher-subagents.ts");
const modules = join(stage, "npm", "node_modules");

const scratch = mkdtempSync(join(tmpdir(), "cypher-subagents-staged-"));
after(() => rmSync(scratch, { recursive: true, force: true }));
const agentDir = join(scratch, "agent");
mkdirSync(agentDir, { recursive: true });

const ORCHESTRATOR = "# You are the Orchestrator";
const GUARD = "# Subagent Usage Policy: Automatic Delegation Disabled";
const count = (text, needle) => text.split(needle).length - 1;

test("the bundle: the extension and the built-in profiles ship, pi-agent-squad does not", () => {
  assert.ok(existsSync(EXTENSION));
  for (const name of ["actor", "planner", "reviewer"]) assert.ok(existsSync(join(stage, "agents", `${name}.md`)), name);
  assert.ok(existsSync(join(stage, "tools", "subagent-orchestrator.md")));
  assert.ok(!existsSync(join(modules, "pi-agent-squad")), "no pi-agent-squad package");
  assert.ok(!existsSync(join(stage, "patches")), "no squad patches (none of the patch scripts ship)");
  assert.ok(!("pi-agent-squad" in JSON.parse(readFileSync(join(stage, "runtime.json"), "utf8")).plugins), "nor is it offered as a plugin");
});

// Deliberate departures from the frozen squad registrations, each with its decision. The fixture
// stays as it was taken; these are applied to it before the byte comparison.
// - `readonly` (owner decision 2026-12-12, runtimes.md §17): a read-only run's bash really runs in
//   a read-only sandbox, so the parameter no longer says it is only metadata.
const READONLY_OLD = "Declare whether this run is read-only; used as orchestration metadata, not as a write sandbox";
const READONLY_NOW = "true: this run may not write project files (its bash runs in a read-only sandbox; temp dirs stay writable). A read-only profile is always read-only.";
function withDecisions(tool) {
  if (tool.name !== "subagent" || tool.parameters?.properties?.readonly?.description !== READONLY_OLD) return tool;
  const next = structuredClone(tool);
  next.parameters.properties.readonly.description = READONLY_NOW;
  next["parameters#json"] = tool["parameters#json"].replace(JSON.stringify(READONLY_OLD), JSON.stringify(READONLY_NOW));
  assert.notEqual(next["parameters#json"], tool["parameters#json"], "the schema bytes carry the old description");
  return next;
}

test("registrations: what Pi receives is what the patched pi-agent-squad registered (parent and child)", async () => {
  const before = JSON.parse(readFileSync(join(here, "..", "tools", "fixtures", "pi-subagents-bf6e9d35.json"), "utf8"));
  for (const role of ["parent", "child"]) before[role].tools = before[role].tools.map(withDecisions);
  const now = await snapshot(stage, EXTENSION);
  for (const role of ["parent", "child"]) {
    assert.deepEqual(now[role].tools.map((tool) => tool.name), before[role].tools.map((tool) => tool.name), `${role}: the same tools`);
    for (const [index, tool] of before[role].tools.entries()) {
      assert.deepEqual(now[role].tools[index], tool, `${role} ${tool.name}`);
      assert.equal(now[role].tools[index]["parameters#json"], tool["parameters#json"], `${role} ${tool.name}: the schema's bytes`);
    }
    assert.deepEqual(now[role].commands, before[role].commands, `${role}: commands`);
    assert.equal(now[role].appended, before[role].appended, `${role}: the prompt section`);
  }
  assert.equal(now.child.tools.some((tool) => tool.name === "subagent"), false, "a child never delegates further");
});

// ---- the delegation section through Pi's own prompt options (the prompt-options patch's cases) ----
const pi = await import(pathToFileURL(join(modules, "@earendil-works/pi-coding-agent", "dist", "core", "extensions", "index.js")).href);

async function agentStart({ orchestrate }) {
  const saved = process.env.PI_CODING_AGENT_DIR;
  process.env.PI_CODING_AGENT_DIR = agentDir;
  try {
    const cwd = mkdtempSync(join(scratch, "cwd-"));
    const runtime = pi.createExtensionRuntime();
    const loaded = await pi.loadExtensions([EXTENSION], cwd, undefined, runtime);
    assert.deepEqual(loaded.errors, []);
    const entries = orchestrate === undefined ? [] : [{ type: "custom", customType: "orchestrator-mode", data: { enabled: orchestrate } }];
    const sessionManager = { getEntries: () => entries, getBranch: () => entries, getSessionId: () => "prompt-options" };
    const runner = new pi.ExtensionRunner(loaded.extensions, runtime, cwd, sessionManager, undefined);
    const result = await runner.emitBeforeAgentStart({ messageType: "user", prompt: "hello" }, {
      cwd,
      selectedTools: ["read"],
      contextFiles: [{ path: join(cwd, "AGENTS.md"), content: "project rules" }],
    });
    const options = result.systemPromptOptions;
    let rendered;
    const probe = await pi.loadExtensionFromFactory((api) => api.on("before_agent_start", (event) => void (rendered = event.systemPrompt)), cwd, undefined, runtime);
    await new pi.ExtensionRunner([probe], runtime, cwd, sessionManager, undefined).emitBeforeAgentStart({ messageType: "user", prompt: "hello" }, options);
    return { rendered, options };
  } finally {
    process.env.PI_CODING_AGENT_DIR = saved;
  }
}

test("/orchestrate on appends the orchestrator prompt through the prompt options and keeps the rest", async () => {
  const { rendered, options } = await agentStart({ orchestrate: true });
  assert.equal(options.forceSystemPrompt, undefined);
  assert.equal(count(rendered, ORCHESTRATOR), 1);
  assert.ok(rendered.includes("project rules"));
  assert.ok(!rendered.includes(GUARD));
});

test("/orchestrate off, and never toggled: the delegation guard, once", async () => {
  for (const orchestrate of [false, undefined]) {
    const { rendered, options } = await agentStart({ orchestrate });
    assert.equal(options.forceSystemPrompt, undefined);
    assert.equal(count(rendered, GUARD), 1);
    assert.ok(rendered.includes("project rules"));
    assert.ok(!rendered.includes(ORCHESTRATOR));
  }
});

// ---- a real Pi parent ----

/** The engine the extension reaches through CYPHER_ENGINE_CLIENT_MODULE: child chats it records in FAKE_ENGINE_DIR. */
const fakeEngine = join(scratch, "fake-engine.mjs");
writeFileSync(
  fakeEngine,
  `import { appendFileSync, existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
const dir = process.env.FAKE_ENGINE_DIR;
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const log = (entry) => appendFileSync(join(dir, "calls.jsonl"), JSON.stringify(entry) + "\\n");
const starts = () => (existsSync(join(dir, "calls.jsonl")) ? readFileSync(join(dir, "calls.jsonl"), "utf8").split("\\n").filter((line) => line.includes('"StartSubagent"')).length : 0);
export async function connectEngine({ socketPath }) {
  if (!socketPath) throw new Error("no socket");
  return {
    async call(method, params) {
      log({ method, params });
      if (method !== "StartSubagent") return {};
      const id = "child-" + starts();
      writeFileSync(join(dir, id + ".json"), JSON.stringify(params));
      return { childChatId: id };
    },
    async *subscribe(method, params, { signal } = {}) {
      log({ method, params });
      const run = JSON.parse(readFileSync(join(dir, params.chatId + ".json"), "utf8"));
      yield { type: "sessionStarted", harness: "pi", model: run.model ?? "script/child", tools: [], cwd: "/", sessionId: "s-" + params.chatId, assistantMessageId: "a" };
      const done = join(dir, params.chatId + ".done");
      // A sync child finishes once FAKE_ENGINE_TOGETHER children have started: run one at a time, it never would.
      const together = Number(process.env.FAKE_ENGINE_TOGETHER || 1);
      while (!signal?.aborted) {
        if (existsSync(done)) {
          const text = readFileSync(done, "utf8");
          yield { type: "toolCall", call: { name: "bash", input: { command: "cargo test" } } };
          yield { type: "textDelta", text };
          yield { type: "done", status: "completed", result: text, error: null, sessionId: "s" };
          return;
        }
        if (run.mode === "sync" && starts() >= together) writeFileSync(done, run.agent + " finished: " + (run.prompt ?? run.task));
        await sleep(40);
      }
    },
    close() {},
  };
}
`,
);

/** The scripted model: SCRIPT_FILE's steps in order (a step: text, or tool calls in one message); a background result is answered by echoing it; with no step left, "done" and which delegation section the prompt has. */
const provider = join(scratch, "script-provider.ts");
writeFileSync(
  provider,
  `import { readFileSync } from "node:fs";
import { createFauxCore, fauxAssistantMessage, fauxToolCall } from "@earendil-works/pi-ai";
export default function (pi) {
  const steps = JSON.parse(readFileSync(process.env.SCRIPT_FILE, "utf8"));
  let next = 0;
  const core = createFauxCore({ api: "script-api", provider: "script", models: [{ id: "m" }] });
  const respond = (context) => {
    const last = context.messages.at(-1);
    const lastText = JSON.stringify(last?.content ?? "");
    if (/\\[background subagent (done|error)\\]/.test(lastText)) return fauxAssistantMessage("saw: " + lastText.slice(1, 160));
    const step = steps[next++];
    // The system prompt travels as a system message in the transcript.
    const all = JSON.stringify(context.messages);
    if (!step) return fauxAssistantMessage("done" + (all.includes("${GUARD}") ? " (guarded)" : "") + (all.includes("${ORCHESTRATOR}") ? " (orchestrating)" : ""));
    if (typeof step === "string") return fauxAssistantMessage(step);
    return fauxAssistantMessage(step.map((call) => fauxToolCall(call.tool, call.args)), { stopReason: "toolUse" });
  };
  core.setResponses(Array.from({ length: 64 }, () => respond));
  pi.registerProvider("script", {
    baseUrl: "http://127.0.0.1:9", apiKey: "x", api: "script-api",
    models: [{ id: "m", name: "m", reasoning: true, input: ["text"], cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: 100000, maxTokens: 1000 }],
    streamSimple: core.streamSimple,
  });
}
`,
);

/** One Pi process of the parent chat, in RPC mode, as the engine spawns it. */
function parent({ steps, engineDir, sessionDir, sessionId, together = 1 }) {
  const scriptFile = join(scratch, `script-${randomUUID()}.json`);
  writeFileSync(scriptFile, JSON.stringify(steps));
  const child = spawn(
    join(stage, "bin", "pi"),
    ["--mode", "rpc", "--no-extensions", "-e", provider, "-e", EXTENSION, "--model", "script/m", ...(sessionDir ? ["--session-dir", sessionDir, "--session-id", sessionId] : ["--no-session"])],
    {
      cwd: scratch,
      env: {
        PATH: process.env.PATH,
        HOME: scratch,
        TMPDIR: scratch,
        PI_CODING_AGENT_DIR: agentDir,
        PI_PACKAGE_DIR: join(stage, "pi"),
        SCRIPT_FILE: scriptFile,
        CYPHER_CHAT_ID: "parent-chat",
        CYPHER_ENGINE_SOCKET: join(scratch, "engine.sock"),
        CYPHER_ENGINE_CLIENT_MODULE: fakeEngine,
        CYPHER_SUBAGENT_BRIDGE: "2",
        FAKE_ENGINE_DIR: engineDir,
        FAKE_ENGINE_TOGETHER: String(together),
      },
      stdio: ["pipe", "pipe", "pipe"],
    },
  );
  let stderr = "";
  child.stderr.on("data", (chunk) => (stderr += chunk));
  const events = [];
  const waiters = [];
  createInterface({ input: child.stdout }).on("line", (line) => {
    let event;
    try {
      event = JSON.parse(line);
    } catch {
      return;
    }
    events.push(event);
    for (const waiter of [...waiters]) waiter();
  });
  const until = (check, what, ms = 30_000) =>
    new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`timed out waiting for ${what}\n${stderr}`)), ms);
      const look = () => {
        const found = check(events);
        if (!found) return;
        clearTimeout(timer);
        waiters.splice(waiters.indexOf(look), 1);
        resolve(found);
      };
      waiters.push(look);
      look();
    });
  const send = (message) => child.stdin.write(`${JSON.stringify({ type: "prompt", message })}\n`);
  const turns = () => events.filter((event) => event.type === "agent_end").length;
  const answers = () =>
    events
      .filter((event) => event.type === "message_end" && event.message?.role === "assistant")
      .map((event) => (event.message.content ?? []).map((part) => part.text ?? "").join(""))
      .filter(Boolean);
  const results = () => events.filter((event) => event.type === "tool_execution_end").map((event) => ({ tool: event.toolName, text: (event.result?.content ?? []).map((part) => part.text ?? "").join("") }));
  const boards = () => events.filter((event) => event.type === "extension_ui_request" && event.method === "setStatus" && event.statusKey === "cypher.subagents.v1").map((event) => (event.statusText ? JSON.parse(event.statusText) : { runs: [] }));
  const notices = () => events.filter((event) => event.type === "extension_ui_request" && event.method === "notify").map((event) => event.message);
  const stop = () => new Promise((resolve) => (child.exitCode !== null ? resolve() : (child.once("exit", resolve), child.kill())));
  return { send, until, turns, answers, results, boards, notices, stop, events };
}

const engineCalls = (dir) => (existsSync(join(dir, "calls.jsonl")) ? readFileSync(join(dir, "calls.jsonl"), "utf8").trim().split("\n").map((line) => JSON.parse(line)) : []);
const freshEngine = () => {
  const dir = mkdtempSync(join(scratch, "engine-"));
  return dir;
};

test("a Pi parent runs two subagents in parallel as child chats; the board over RPC carries both child chats", async () => {
  const engineDir = freshEngine();
  const p = parent({
    engineDir,
    together: 2,
    steps: [[{ tool: "subagent", args: { agent: "planner", task: "plan the panel" } }, { tool: "subagent", args: { agent: "reviewer", task: "review the diff", model: "script/m", thinking: "low" } }]],
  });
  try {
    p.send("delegate both");
    await p.until(() => p.turns() >= 1, "the turn");
    const starts = engineCalls(engineDir).filter((call) => call.method === "StartSubagent").map((call) => call.params);
    assert.equal(starts.length, 2, "both started before either finished (each waits for the other)");
    const planner = starts.find((s) => s.agent === "planner");
    const reviewer = starts.find((s) => s.agent === "reviewer");
    assert.equal(planner.parentChatId, "parent-chat");
    assert.equal(planner.mode, "sync");
    assert.equal(planner.thinking, "xhigh", "the built-in planner profile");
    assert.ok(planner.systemPrompt.length > 100);
    assert.deepEqual(planner.tools, ["read", "bash", "grep", "find", "ls"]);
    assert.deepEqual([reviewer.model, reviewer.thinking], ["script/m", "low"], "model options, resolved against Pi's registry");
    assert.ok(planner.messageRoot && planner.messageRoot === reviewer.messageRoot, "one channel root per parent session");
    assert.deepEqual(
      p.results().map((r) => r.text).sort(),
      ["planner finished: plan the panel", "reviewer finished: review the diff"],
    );
    const last = p.boards().at(-1);
    assert.deepEqual(last.runs.map((run) => [run.agent, run.mode, run.status, Boolean(run.toolCallId)]).sort(), [["planner", "sync", "done", true], ["reviewer", "sync", "done", true]]);
    assert.deepEqual(last.runs.map((run) => run.childChatId).sort(), ["child-1", "child-2"]);
    assert.ok(p.boards().some((board) => board.runs.some((run) => run.progress?.startsWith("bash: cargo test"))), "the child's tool calls as the row's progress");
    assert.match(p.answers().at(-1), /^done \(guarded\)$/, "the delegation guard is in the prompt by default");
  } finally {
    await p.stop();
  }
});

test("a background subagent: the call returns at once, the parent's turn ends, the result arrives later as a turn of its own", async () => {
  const engineDir = freshEngine();
  const p = parent({ engineDir, steps: [[{ tool: "subagent", args: { agent: "actor", task: "long job", async: true } }]] });
  try {
    p.send("start it in the background");
    await p.until(() => p.turns() >= 1, "the first turn");
    assert.match(p.results()[0].text, /^Started background subagent actor at address actor#\S+ \(run \S+\)\./);
    assert.equal(p.turns(), 1, "the parent is idle");
    const [start] = engineCalls(engineDir).filter((call) => call.method === "StartSubagent");
    assert.equal(start.params.mode, "async");
    // The child finishes while the parent sits idle.
    writeFileSync(join(engineDir, "child-1.done"), "all done in the background");
    await p.until(() => p.turns() >= 2, "the background result's turn");
    assert.match(p.answers().at(-1), /^saw: .*\[background subagent done\] Subagent actor done \(run \S+\)\\n\\n--- result ---\\nall done in the background/);
    const message = p.events.find((event) => event.type === "message_end" && event.message?.role === "custom");
    assert.equal(message?.message?.customType, "pi_subagent_background_event");
    assert.equal(p.boards().at(-1).runs[0].status, "done");
  } finally {
    await p.stop();
  }
});

test("the outbox: the parent's Pi process ends while its background child works; the next process of the session delivers the result once", async () => {
  const engineDir = freshEngine();
  const sessionDir = mkdtempSync(join(scratch, "sessions-"));
  const sessionId = randomUUID();
  const first = parent({ engineDir, sessionDir, sessionId, steps: [[{ tool: "subagent", args: { agent: "actor", task: "slow job", async: true } }]] });
  try {
    first.send("start it");
    await first.until(() => first.turns() >= 1, "the first turn");
    await first.until(() => first.boards().some((board) => board.runs[0]?.childChatId === "child-1"), "the child chat");
  } finally {
    await first.stop(); // the idle parent closes (D9's idle close, a restart): the child lives on
  }
  writeFileSync(join(engineDir, "child-1.done"), "finished while the parent was gone");

  const second = parent({ engineDir, sessionDir, sessionId, steps: ["hello again"] });
  try {
    second.send("anything new?");
    await second.until(() => second.answers().some((text) => text.includes("finished while the parent was gone")), "the recovered result");
    const order = second.events.filter((event) => event.type === "message_end" && ["user", "custom"].includes(event.message?.role)).map((event) => event.message.role);
    assert.deepEqual(order, ["user", "custom"], "after the owner's prompt (a steer into that turn), not ahead of it");
    assert.equal(engineCalls(engineDir).filter((call) => call.method === "WatchAgentEvents" && call.params.chatId === "child-1").length, 2, "watched again from the child's journal");
  } finally {
    await second.stop();
  }
  const third = parent({ engineDir, sessionDir, sessionId, steps: ["third"] });
  try {
    third.send("again");
    await third.until(() => third.turns() >= 1, "the third process's turn");
    await new Promise((resolve) => setTimeout(resolve, 300));
    assert.ok(!third.answers().some((text) => text.startsWith("saw:")), "delivered once");
  } finally {
    await third.stop();
  }
});

test("the commands: /subagents, /orchestrate on (then the orchestrator prompt), /subagent-status", async () => {
  const engineDir = freshEngine();
  const p = parent({ engineDir, steps: [] });
  try {
    p.send("/subagents");
    const list = await p.until(() => p.notices().find((text) => text.startsWith("Available subagents:")), "the list");
    assert.match(list, /- planner: .* \[read-only\] \[thinking: xhigh\] \[tools: read,bash,grep,find,ls\]/);
    assert.match(list, /- actor: /);
    p.send("/orchestrate on");
    await p.until(() => p.notices().some((text) => text.startsWith("Adaptive orchestration enabled")), "orchestration on");
    p.send("/subagent-status");
    await p.until(() => p.notices().includes("Subagent tasks: none\n"), "the status");
    p.send("go");
    await p.until(() => p.turns() >= 1, "a turn");
    assert.equal(p.answers().at(-1), "done (orchestrating)");
  } finally {
    await p.stop();
  }
});
