// Phase 2b of the Claude driver against a fake query() (docs/design/runtimes.md §6.3, §6.4,
// §10, D4): the subagent tool (two calls in flight at once, a background result delivered
// later), ask_user's batch and comment stages as the Pi harness's questions, the fork's
// policy sidecar, Artifact delete asking with permission control off at Full access, and a
// real `sleep 30 &` that survives its call and dies with the driver.
import assert from "node:assert/strict";
import { createReadStream, existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { writeFile } from "node:fs/promises";
import { execFileSync } from "node:child_process";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { mock, test } from "node:test";

import { askUserTool, FREEFORM_SENTINEL } from "../tools/ask-user.ts";
import { chatDelegationSection, ORCHESTRATOR_PROMPT_MARKER, SUBAGENT_USAGE_DISABLED_GUARD, subagents } from "../tools/subagent.ts";
import { chatPermissions } from "./claude-host.ts";
import { Driver, transcriptDir } from "./driver.ts";
import { FILE_REFERENCES } from "../features/prompt-blocks.ts";
import { FAILURE_LIMIT_MS, progress } from "../test-support/waits.mjs";

// Every Claude chat's prompt opens with Cypher's file references (features/prompt-blocks.ts, commands.md §1.2).
const own = (append) => (append.startsWith(`${FILE_REFERENCES}\n\n`) ? append.slice(FILE_REFERENCES.length + 2) : append);

// Every fake below bumps at each of its boundaries; `until` waits for those, never for time.
const { bump, until } = progress();
const turn = () => new Promise((resolve) => setImmediate(resolve));
/**
 * A named pipe. `closedByAll` resolves, once the pipe is open at both ends (a writer must have it
 * open first), to the promise of its end: every writer has closed it (a process holding it died).
 */
const fifo = (name) => {
  const path = join(scratch, `${name}-${Math.random()}.fifo`);
  execFileSync("mkfifo", [path]);
  return path;
};
const closedByAll = (path) =>
  new Promise((opened, failed) => {
    const stream = createReadStream(path);
    const ended = new Promise((resolve, reject) => stream.on("end", resolve).on("error", reject));
    stream.on("open", () => opened({ ended })).on("error", failed).resume();
  });
const scratch = mkdtempSync(join(tmpdir(), "cypher-claude-driver-2b-"));

function fakeZ() {
  const chain = () => {
    const node = new Proxy(function () {}, { get: (_target, key) => (key === "then" ? undefined : () => node), apply: () => node });
    return node;
  };
  return new Proxy({}, { get: () => () => chain() });
}

function fakeSdk() {
  // `consumed`: SDK messages the driver has finished with (it asked for the next one).
  const state = { options: undefined, pushed: [], consumed: 0, closed: false, feed: undefined, tools: new Map() };
  const queue = [];
  let wake;
  state.feed = (...messages) => {
    queue.push(...messages);
    wake?.();
  };
  const query = ({ prompt, options }) => {
    state.options = options;
    (async () => {
      for await (const message of prompt) {
        state.pushed.push(message);
        bump();
      }
    })();
    return {
      async *[Symbol.asyncIterator]() {
        while (!state.closed) {
          while (queue.length) {
            yield queue.shift();
            state.consumed++;
            bump();
          }
          await new Promise((resolve) => (wake = resolve));
        }
      },
      async interrupt() {},
      close() {
        state.closed = true;
        wake?.();
      },
    };
  };
  const sdk = {
    z: fakeZ(),
    tool: (name, _description, _shape, handler, extras) => {
      state.tools.set(name, { handler, extras });
      return { name };
    },
    createSdkMcpServer: (options) => ({ type: "sdk", name: options.name, instance: {} }),
  };
  return { state, query, sdk };
}

function harness(overrides = {}) {
  const sdk = fakeSdk();
  const out = [];
  const driver = new Driver({
    query: sdk.query,
    sdk: sdk.sdk,
    write: (frame) => {
      out.push(JSON.parse(JSON.stringify(frame)));
      bump();
    },
    versions: { sdk: "0.3.321", cli: "2.1.321" },
    tools: async () => [],
    permissions: () => ({ async syncLevel() {}, enforcing: false, floorOnly: false, config: { judge: {} }, useHost() {}, reload() {}, setTurn() {}, async stopProxy() {} }),
    pidFile: join(scratch, `pids-${Math.random()}.jsonl`),
    exit: (code) => out.push({ type: "exit", code }),
    ...overrides,
  });
  return { driver, sdk, out };
}

const call = (sdk, name, args, id) => sdk.state.tools.get(name).handler(args, { _meta: { "claudecode/toolUseId": id }, signal: new AbortController().signal });

/** An engine for cypher-host: StartSubagent mints a child chat; WatchAgentEvents streams what the test releases. */
function fakeEngine() {
  const engine = { started: [], queued: [], streams: new Map() };
  engine.release = (childChatId, events) => {
    const stream = engine.streams.get(childChatId);
    stream.events.push(...events);
    stream.wake?.();
  };
  engine.connect = async () => ({
    async call(method, params) {
      if (method === "StartSubagent") {
        engine.started.push(params);
        const childChatId = `child-${engine.started.length}`;
        engine.streams.set(childChatId, { events: [], wake: undefined });
        bump();
        return { childChatId };
      }
      if (method === "QueueCommand") engine.queued.push(params);
      bump();
      return {};
    },
    async *subscribe(_method, params, options) {
      const stream = engine.streams.get(params.chatId);
      while (!options?.signal?.aborted) {
        while (stream.events.length) yield stream.events.shift();
        await new Promise((resolve) => {
          stream.wake = resolve;
          options?.signal?.addEventListener("abort", resolve, { once: true });
        });
      }
    },
    close() {},
  });
  return engine;
}

function agentsDir() {
  const dir = join(scratch, `agents-${Math.random()}`);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "reviewer.md"), "---\nname: reviewer\ndescription: Reviews\ntools: read, grep, bash\nmodel: openai/gpt-5.5\n---\nYou review.\n");
  writeFileSync(join(dir, "actor.md"), "---\nname: actor\ndescription: Acts\n---\nYou act.\n");
  return dir;
}

test("subagent: two calls in flight at once (readOnlyHint), both results returned; the profile and model go to StartSubagent as given", async () => {
  const engine = fakeEngine();
  const dir = agentsDir();
  const { driver, sdk } = harness({ tools: async (_config, self) => [subagents({ agentDirs: () => [dir], deliver: (text) => self.deliver(text), connect: engine.connect, env: { CYPHER_CHAT_ID: "parent-1" }, messageRoot: join(scratch, "root"), parentModel: () => "claude-bridge/claude-haiku-5-5" }).tool] });
  await driver.handle({ type: "start", config: { cwd: scratch } });
  assert.deepEqual(sdk.state.tools.get("subagent").extras, { annotations: { readOnlyHint: true } });
  const first = call(sdk, "subagent", { agent: "reviewer", task: "review A" }, "toolu_a");
  const second = call(sdk, "subagent", { agent: "actor", task: "do B", thinking: "high" }, "toolu_b");
  // Both started before either finished.
  await until(() => engine.started.length === 2, "both child chats");
  assert.equal(engine.started.length, 2);
  const [a, b] = engine.started;
  assert.equal(a.parentChatId, "parent-1");
  assert.equal(a.mode, "sync");
  assert.equal(a.toolCallId, "toolu_a");
  assert.deepEqual(a.tools, ["read", "grep", "bash"]);
  assert.equal(a.model, "openai/gpt-5.5");
  assert.equal(a.systemPrompt, "You review.");
  // A thinking-only call keeps the parent's model (as Pi), named as Pi names it.
  assert.equal(b.model, "claude-bridge/claude-haiku-5-5");
  assert.equal(b.thinking, "high");
  assert.ok(!("harness" in a) && !("runtime" in a));
  engine.release("child-2", [{ type: "sessionStarted", model: "claude-haiku-5-5" }, { type: "done", status: "completed", result: "B done" }]);
  engine.release("child-1", [{ type: "sessionStarted" }, { type: "textDelta", text: "A " }, { type: "done", status: "completed", result: "A looks fine" }]);
  const [ra, rb] = await Promise.all([first, second]);
  assert.deepEqual(ra, { content: [{ type: "text", text: "A looks fine" }] });
  assert.deepEqual(rb, { content: [{ type: "text", text: "B done" }] });
  // Pi's texts for an unknown agent and a bare model id.
  // They are failures, so the call is one (round 6 step 4: an unknown agent's chip showed a green check on agy).
  const unknown = await call(sdk, "subagent", { agent: "nobody", task: "x" }, "toolu_c");
  assert.match(unknown.content[0].text, /^Unknown subagent "nobody"\. Available: (reviewer, actor|actor, reviewer)$/);
  assert.equal(unknown.isError, true, "an unknown agent fails the call");
  const bareModel = await call(sdk, "subagent", { agent: "actor", task: "x", model: "gpt-5.5" }, "toolu_d");
  assert.equal(bareModel.content[0].text, 'Model "gpt-5.5" must be given as provider/model.');
  assert.equal(bareModel.isError, true, "a launch it refuses fails the call");
  await driver.close();
});

test("subagent async: the call returns at once; the result reaches the parent chat later, not as the owner's words", async () => {
  const engine = fakeEngine();
  const dir = agentsDir();
  const { driver, sdk } = harness({ tools: async (_config, self) => [subagents({ agentDirs: () => [dir], deliver: (text) => self.deliver(text), connect: engine.connect, env: { CYPHER_CHAT_ID: "parent-1" }, messageRoot: join(scratch, "root"), mint: () => "0123456789abcdef" }).tool] });
  await driver.handle({ type: "start", config: { cwd: scratch } });
  const reply = await call(sdk, "subagent", { agent: "actor", task: "long job", async: true }, "toolu_bg");
  assert.deepEqual(reply, {
    content: [{ type: "text", text: "Started background subagent actor at address actor#01234567 (run 01234567). Send messages to that address to reach this exact process; the logical name actor resolves to the newest active run." }],
  });
  await until(() => engine.started.length === 1, "the child chat");
  assert.equal(engine.started[0].mode, "async");
  assert.equal(engine.started[0].toolCallId, "toolu_bg");
  assert.equal(sdk.state.pushed.length, 0);
  engine.release("child-1", [{ type: "done", status: "completed", result: "all done" }]);
  await until(() => sdk.state.pushed.length >= 1, "the background result");
  // Barrier: a second delivery would come through the same promise chains.
  await turn();
  assert.equal(sdk.state.pushed.length, 1);
  assert.equal(sdk.state.pushed[0].message.content, "[background subagent done] Subagent actor done (run 01234567)\n\n--- result ---\nall done");
  assert.equal(sdk.state.pushed[0].priority, undefined);
  assert.deepEqual(driver.conversation, []);
  await driver.close();
});

test("the delegation section ends a Claude parent's prompt, as on Pi: the guard, the orchestrator prompt once the sidecar says /orchestrate on; a child's has none", async () => {
  const section = (configDir, env) => {
    const { driver, sdk } = harness({ promptSection: (self) => chatDelegationSection(self.chatHost?.transcript() ?? [], self.config?.appendSystemPrompt ?? "", env) });
    return { driver, sdk, start: () => driver.handle({ type: "start", config: { cwd: scratch, configDir, appendSystemPrompt: "PROFILE" } }) };
  };
  const parent = section(join(scratch, `cc-${Math.random()}`), {});
  await parent.start();
  assert.ok(own(parent.sdk.state.options.systemPrompt.append).startsWith("PROFILE"));
  assert.ok(parent.sdk.state.options.systemPrompt.append.endsWith(SUBAGENT_USAGE_DISABLED_GUARD));
  await parent.driver.close();

  // A resumed chat whose sidecar holds `/orchestrate on` (the entry Pi's command writes).
  const configDir = join(scratch, `cc-${Math.random()}`);
  const dir = transcriptDir(scratch, configDir);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "sess-o.cypher.jsonl"), `${JSON.stringify({ type: "orchestrator-mode", data: { enabled: true } })}\n`);
  const orchestrating = harness({ promptSection: (self) => chatDelegationSection(self.chatHost?.transcript() ?? [], "", {}) });
  await orchestrating.driver.handle({ type: "start", config: { cwd: scratch, configDir, resume: "sess-o" } });
  assert.match(own(orchestrating.sdk.state.options.systemPrompt.append), new RegExp(`^${ORCHESTRATOR_PROMPT_MARKER}`));
  assert.ok(!orchestrating.sdk.state.options.systemPrompt.append.includes(SUBAGENT_USAGE_DISABLED_GUARD));
  await orchestrating.driver.close();

  const child = section(join(scratch, `cc-${Math.random()}`), { PI_SUBAGENT_ROLE: "child" });
  await child.start();
  assert.equal(own(child.sdk.state.options.systemPrompt.append), "PROFILE", "a child never delegates further");
  await child.driver.close();
});

test("ask_user: a batch with comments asks each stage as the Pi harness's question; the model reads pi-ask-user's text", async () => {
  const { driver, sdk, out } = harness({ tools: async () => [askUserTool()] });
  await driver.handle({ type: "start", config: { cwd: scratch } });
  const pending = call(sdk, "ask_user", { question: "Two things", allowComment: true, questions: [{ question: "Colour?", context: "for the logo", options: ["red", { title: "blue", description: "calm" }] }, { question: "Size?", options: [{ title: "S" }, { title: "L" }], allowMultiple: true }] }, "toolu_ask");
  const answers = ["blue", "looks calm", "S, L", ""];
  const asked = [];
  for (const label of answers) {
    const nth = () => out.filter((f) => f.type === "policyAsk")[asked.length];
    await until(nth, `ask ${asked.length + 1}`);
    const frame = nth();
    asked.push(frame);
    await driver.handle({ type: "answer", requestId: frame.requestId, answers: [{ questionId: frame.requestId, labels: [label] }] });
  }
  const result = await pending;
  const questions = asked.map((frame) => {
    assert.equal(frame.toolUseId, "toolu_ask");
    assert.equal(frame.questions.length, 1);
    const { id, ...rest } = frame.questions[0];
    assert.equal(id, frame.requestId);
    return rest;
  });
  const colour = "Two things\n(1/2) Colour?\n\nContext:\nfor the logo";
  const size = "Two things\n(2/2) Size?";
  assert.deepEqual(questions, [
    { header: colour, question: colour, options: ["red", "blue", FREEFORM_SENTINEL], multiSelect: false },
    { header: "Optional comment", question: `${colour}\n\nSelected option:\n- blue`, options: [], multiSelect: false },
    { header: "Your answer", question: `${size}\n\nOptions (select one or more):\n1. S\n2. L`, options: [], multiSelect: false },
    { header: "Optional comment", question: `${size}\n\nSelected options:\n- S\n- L`, options: [], multiSelect: false },
  ]);
  assert.deepEqual(result, { content: [{ type: "text", text: "Two things\nUser answered 2 of 2 questions:\n1. Colour? → blue — looks calm\n2. Size? → S, L" }] });

  // One question, cancelled at the comment stage: pi-ask-user's cancel text.
  const single = call(sdk, "ask_user", { question: "Ship?", options: ["yes", "no"], allowComment: true }, "toolu_one");
  for (const labels of [["yes"], []]) {
    const seen = asked.length;
    const nth = () => out.filter((f) => f.type === "policyAsk")[seen];
    await until(nth, `ask ${seen + 1}`);
    const frame = nth();
    asked.push(frame);
    await driver.handle({ type: "answer", requestId: frame.requestId, answers: labels.length ? [{ questionId: frame.requestId, labels }] : [] });
  }
  assert.deepEqual(await single, { content: [{ type: "text", text: "User cancelled the question" }] });
  await driver.close();
});

test("fork: the parent's policy sidecar is copied to the fork's session, read once", async () => {
  const configDir = join(scratch, `cc-${Math.random()}`);
  const dir = transcriptDir(scratch, configDir);
  mkdirSync(dir, { recursive: true });
  const parent = join(dir, "sess-0.cypher.jsonl");
  writeFileSync(parent, `${JSON.stringify({ type: "cypher-permissions-grant", data: { path: "/w/a" }, time: "2026-11-27T00:00:00.000Z" })}\n`);
  const { driver, sdk } = harness();
  await driver.handle({ type: "start", config: { cwd: scratch, resume: "sess-0", forkSession: true, configDir } });
  await driver.handle({ type: "send", uuid: "u-1", text: "hi" });
  sdk.state.feed({ type: "system", subtype: "init", session_id: "sess-fork", model: "claude-haiku-5-5", cwd: scratch, tools: ["Read"], slash_commands: [] });
  await until(() => sdk.state.consumed === 1, "the driver to process init");
  const fork = join(dir, "sess-fork.cypher.jsonl");
  assert.ok(existsSync(fork));
  assert.equal(readFileSync(fork, "utf8"), readFileSync(parent, "utf8"));
  const custom = driver.chatHost.transcript().filter((entry) => entry.type === "custom");
  assert.deepEqual(custom, [{ type: "custom", customType: "cypher-permissions-grant", data: { path: "/w/a" } }]);
  // Later entries go to the fork's file only.
  driver.chatHost.appendEntry("cypher-permissions-note", { n: 1 });
  assert.equal(readFileSync(parent, "utf8").trim().split("\n").length, 1);
  assert.equal(readFileSync(fork, "utf8").trim().split("\n").length, 2);
  await driver.close();
});

test("Artifact delete asks the owner even with permission control off at Full access (D4)", async () => {
  const before = process.env.CYPHER_PERMISSION_LEVEL;
  process.env.CYPHER_PERMISSION_LEVEL = "full-access";
  try {
    const agentDir = join(scratch, `agent-${Math.random()}`);
    mkdirSync(agentDir, { recursive: true });
    const { driver, sdk, out } = harness({ permissions: (config) => chatPermissions({ agentDir, cwd: config.cwd, enabled: false }) });
    await driver.handle({ type: "start", config: { cwd: scratch } });
    const preToolUse = sdk.state.options.hooks.PreToolUse[0].hooks[0];
    for (const [id, input, label, behavior] of [
      ["toolu_del", { action: "delete", url: "https://claude.ai/artifact/abc" }, "Deny", "deny"],
      ["toolu_pub", { file_path: join(scratch, "page.html") }, "Allow once", "allow"],
    ]) {
      const hook = await preToolUse({ hook_event_name: "PreToolUse", tool_name: "Artifact", tool_input: input }, id, {});
      assert.equal(hook.hookSpecificOutput.permissionDecision, "ask", id);
      const ask = out.filter((frame) => frame.type === "policyAsk").at(-1);
      assert.equal(ask.toolUseId, id);
      assert.match(ask.questions[0].question, /^Allow the agent to use Artifact\?/);
      if (id === "toolu_del") assert.match(ask.questions[0].question, /"action": "delete",\n  "url": "https:\/\/claude\.ai\/artifact\/abc"/);
      const decided = sdk.state.options.canUseTool("Artifact", input, { toolUseID: id });
      const option = ask.questions[0].options.find((o) => o.startsWith(label)) ?? label;
      await driver.handle({ type: "answer", requestId: ask.requestId, answers: [{ questionId: ask.requestId, labels: [option] }] });
      assert.equal((await decided).behavior, behavior, `${id}: ${ask.questions[0].options.join(" | ")}`);
    }
    await driver.close();
  } finally {
    if (before === undefined) delete process.env.CYPHER_PERMISSION_LEVEL;
    else process.env.CYPHER_PERMISSION_LEVEL = before;
  }
});

test("bash: `sleep 30 &` survives its call (recorded, not exited), interrupt leaves it, the driver's close kills it", async () => {
  const pidFile = join(scratch, `bg-${Math.random()}.jsonl`);
  const marker = join(scratch, `bg-${Math.random()}.pid`);
  // The sleep holds this pipe open for writing until it dies: its end is the sleep's death.
  const held = fifo("bg");
  const { driver, out } = harness({ pidFile });
  await driver.handle({ type: "start", config: { cwd: scratch } });
  const ops = driver.groups.operations("toolu_bg", "/bin/sh");
  const chunks = [];
  const done = await ops.exec(`sleep 30 > ${held} & echo $! > ${marker}; echo started`, scratch, { onData: (data) => chunks.push(String(data)) });
  // Open before anything may kill it: a writer killed before it opened the pipe would never close it.
  const { ended: died } = await closedByAll(held);
  assert.equal(done.exitCode, 0);
  assert.match(chunks.join(""), /started/);
  const sleeper = Number(readFileSync(marker, "utf8").trim());
  const alive = (pid) => {
    try {
      process.kill(pid, 0);
      return true;
    } catch {
      return false;
    }
  };
  try {
    assert.ok(alive(sleeper), "the background sleep outlives the call");
    const lines = () => readFileSync(pidFile, "utf8").trim().split("\n").map((line) => JSON.parse(line));
    const [spawned] = lines();
    assert.equal(spawned.op, "spawn");
    assert.ok(!lines().some((line) => line.op === "exit"), "its group stays recorded");
    assert.deepEqual(driver.groups.background(), [spawned.pgid]);
    // An interrupt stops running calls only.
    driver.groups.reapRunning();
    assert.ok(alive(sleeper));
    await driver.close();
    const reaped = out.find((frame) => frame.type === "reaped");
    assert.deepEqual(reaped.groups, [{ pgid: spawned.pgid, toolUseId: "toolu_bg", signal: "SIGKILL" }]);
    // Closing the driver killed it: the pipe it held is closed (its exit, not a time).
    await died;
    assert.deepEqual(lines().at(-1), { op: "exit", pgid: spawned.pgid });
    assert.deepEqual(driver.groups.groups(), []);
  } finally {
    if (alive(sleeper)) process.kill(sleeper, "SIGKILL");
  }
});

test("bash: a background job that ends on its own closes its record", async () => {
  const pidFile = join(scratch, `bg2-${Math.random()}.jsonl`);
  // The job is `cat` between two pipes: it ends when the test closes the first, and its end
  // closes the second. The 2 s watch over background groups is the driver's own timer: mocked.
  const input = fifo("in");
  const output = fifo("out");
  mock.timers.enable({ apis: ["setInterval"] });
  try {
    const { driver } = harness({ pidFile });
    await driver.handle({ type: "start", config: { cwd: scratch } });
    await driver.groups.operations("toolu_short", "/bin/sh").exec(`cat ${input} > ${output} &`, scratch, { onData() {} });
    assert.equal(driver.groups.background().length, 1);
    const { ended } = await closedByAll(output);
    await writeFile(input, "");
    await ended;
    mock.timers.tick(2000);
    // The watch asks the kernel whether the group is gone; an orphan's exit is reaped by
    // launchd/init, outside this process, so a zombie can still answer for a moment: a watch
    // tick per event-loop turn until it is reaped (bounded only by the failure limit).
    const limit = Date.now() + FAILURE_LIMIT_MS;
    while (driver.groups.background().length && Date.now() < limit) {
      await turn();
      mock.timers.tick(2000);
    }
    assert.deepEqual(driver.groups.background(), []);
    assert.equal(readFileSync(pidFile, "utf8").trim().split("\n").at(-1), JSON.stringify({ op: "exit", pgid: JSON.parse(readFileSync(pidFile, "utf8").split("\n")[0]).pgid }));
    await driver.close();
  } finally {
    mock.timers.reset();
  }
});
