// The shared `subagent` tool on a Pi parent (docs/design/runtimes.md §6.4, D5, §15.15), wired
// as extensions/cypher-subagents.ts wires it: Pi's call context (cwd, model, launchable models),
// the session branch as the outbox's store (with Pi's custom-message entries as the delivery
// record), `sendMessage` as delivery and as the messaging channel's way into the chat. Against a
// fake engine; no Pi install. The same tool through the Claude driver: claude-driver/phase2b and
// outbox tests; through the staged Pi's own loader: extensions/cypher-subagents.staged.test.mjs.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";

import { drain, progress } from "../test-support/waits.mjs";
import { childMessagingTools } from "./subagent-messages.ts";
import { BACKGROUND_EVENT_TYPE, hasResultDelivery, TASK_STATE_ENTRY } from "./subagent-tasks.ts";
import {
  agentsText,
  bundledAgentsDir,
  delegationSection,
  discoverAgents,
  isChildRun,
  ORCHESTRATOR_MODE_ENTRY,
  ORCHESTRATOR_PROMPT_MARKER,
  orchestrateCommand,
  SUBAGENT_DESCRIPTION,
  SUBAGENT_DESCRIPTION_WITH_MESSAGING,
  SUBAGENT_USAGE_DISABLED_GUARD,
  subagents,
  taskStates,
  updateAgentConfig,
} from "./subagent.ts";

const scratch = mkdtempSync(join(tmpdir(), "cypher-subagent-tool-"));
after(() => {
  for (const feature of features) feature.shutdown();
});
// Every fake below bumps at each of its boundaries; `until` waits for those, never for time.
const { bump, until } = progress();

/**
 * The engine: StartSubagent makes a child chat whose journal WatchAgentEvents replays from the
 * start and then follows (as `EngineRpc::watch_agent_events`); QueueCommand is recorded, and a
 * steer is answered by `onSteer` (the child's reply turn).
 */
function fakeEngine({ onSteer } = {}) {
  const engine = { started: [], queued: [], journals: new Map(), watches: [] };
  engine.emit = (childChatId, ...events) => {
    const journal = engine.journals.get(childChatId);
    journal.events.push(...events);
    for (const wake of journal.wakers.splice(0)) wake();
    bump();
  };
  engine.connect = async () => ({
    async call(method, params) {
      if (method === "StartSubagent") {
        engine.started.push(params);
        const childChatId = `child-${engine.started.length}`;
        engine.journals.set(childChatId, { events: [], wakers: [] });
        bump();
        return { childChatId };
      }
      if (method === "QueueCommand") {
        engine.queued.push(params);
        bump();
        // The child's reply turn comes after the steer was accepted (sendAndWait registered for it first).
        if (params.command.kind === "steer") queueMicrotask(() => onSteer?.(params.chatId, params.command.prompt));
        return {};
      }
      throw new Error(`unexpected ${method}`);
    },
    async *subscribe(_method, params, options) {
      engine.watches.push(params.chatId);
      bump();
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

const started = (model = "openai/gpt-6") => ({ type: "sessionStarted", harness: "pi", model, tools: [], cwd: "/", sessionId: "s", assistantMessageId: "a" });
const answer = (text) => [{ type: "textDelta", text }, { type: "done", status: "completed", result: text, error: null, sessionId: "s" }];

function agentsDir() {
  const dir = join(scratch, `agents-${Math.random()}`);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "planner.md"), "---\nname: planner\ndescription: Plans\nreadonly: true\nthinking: xhigh\ntools: read, grep, bash\n---\nYou plan.\n");
  writeFileSync(join(dir, "actor.md"), "---\nname: actor\ndescription: Acts\n---\nYou act.\n");
  return dir;
}

/** A Pi session: its branch (custom entries and custom messages) and what `sendMessage` sent. */
function piSession() {
  const branch = [];
  const sent = [];
  const injected = [];
  const status = [];
  return {
    branch,
    sent,
    injected,
    status,
    store: { entries: () => branch, append: (type, data) => (branch.push({ type: "custom", customType: type, data }), bump()), delivered: (id) => hasResultDelivery(branch, id) },
    // Pi appends a custom message to the branch once it has taken it.
    deliver: (_text, message) => {
      sent.push(message);
      branch.push({ type: "custom_message", customType: BACKGROUND_EVENT_TYPE, content: message.text, display: true, details: message.details });
      bump();
    },
    inject: (message) => (injected.push(message), bump()),
    sink: (text) => (status.push(text), bump()),
  };
}

const features = [];
/** The feature as the Pi adapter builds it, started as at `session_start`. */
function piParent({ engine, dir, session = piSession(), mint, sessionId = "pi-session" }) {
  const feature = subagents({
    agentDirs: () => [dir],
    context: (chat) => chat,
    deliver: session.deliver,
    inject: session.inject,
    store: session.store,
    connect: engine.connect,
    env: { CYPHER_CHAT_ID: "parent-1" },
    ...(mint ? { mint } : {}),
  });
  feature.start({ id: sessionId, status: session.sink });
  features.push(feature);
  return { feature, session };
}

/** Pi's call context (extensions/cypher-subagents.ts `contextOf`). */
const PI_CONTEXT = {
  cwd: scratch,
  parentModel: "anthropic/claude-opus-5-5",
  models: ["anthropic/claude-sonnet-5-5", "anthropic/claude-opus-5-5", "openai/gpt-6", "relay/gpt-6"],
};
const call = (feature, args, id = `call-${Math.random()}`, extra = {}) => feature.tool.handler(args, { toolUseId: id, chat: PI_CONTEXT, ...extra });
const textOf = (result) => result.content.map((part) => part.text).join("");

test("a Pi parent: one tool on both runtimes, with pi-agent-squad's description (and its messaging sentence, which Pi has)", () => {
  const engine = fakeEngine();
  const { feature } = piParent({ engine, dir: agentsDir() });
  assert.equal(feature.tool.name, "subagent");
  assert.equal(feature.tool.runtimes, undefined, "offered on Pi and on Claude");
  assert.equal(feature.tool.readOnly, true);
  assert.equal(feature.tool.description, SUBAGENT_DESCRIPTION_WITH_MESSAGING);
  assert.ok(SUBAGENT_DESCRIPTION_WITH_MESSAGING.startsWith(SUBAGENT_DESCRIPTION));
  assert.deepEqual(feature.messagingTools().map((tool) => tool.name), ["send_message", "reply_message"]);
  const claude = subagents({ agentDirs: () => [], deliver: () => {} });
  assert.equal(claude.tool.description, SUBAGENT_DESCRIPTION, "no channel: no messaging sentence");
  assert.deepEqual(claude.messagingTools(), []);
});

test("a Pi parent runs two subagents in parallel; each is a child chat with its profile, both answer, the board links both", async () => {
  const engine = fakeEngine();
  const { feature, session } = piParent({ engine, dir: agentsDir() });
  const first = call(feature, { agent: "planner", task: "plan A" }, "call-a");
  const second = call(feature, { agent: "actor", task: "do B", model: "gpt-6" === "x" ? "" : "openai/gpt-6", thinking: "low" }, "call-b");
  await until(() => engine.started.length === 2, "both child chats");
  const [a, b] = [engine.started.find((s) => s.task === "plan A"), engine.started.find((s) => s.task === "do B")];
  assert.deepEqual(
    { agent: a.agent, mode: a.mode, toolCallId: a.toolCallId, systemPrompt: a.systemPrompt, tools: a.tools, thinking: a.thinking, model: a.model, parent: a.parentChatId },
    { agent: "planner", mode: "sync", toolCallId: "call-a", systemPrompt: "You plan.", tools: ["read", "grep", "bash"], thinking: "xhigh", model: undefined, parent: "parent-1" },
  );
  assert.deepEqual([b.model, b.thinking, b.mode], ["openai/gpt-6", "low", "sync"]);
  // Both are in flight at once: the board shows two running rows, each linked to its child chat.
  await until(() => feature.board.snapshot().runs.filter((run) => run.childChatId).length === 2, "both rows linked");
  const live = feature.board.snapshot().runs;
  assert.deepEqual(live.map((run) => [run.agent, run.mode, run.status, run.toolCallId]).sort(), [["actor", "sync", "running", "call-b"], ["planner", "sync", "running", "call-a"]]);
  const childOf = (task) => `child-${engine.started.findIndex((s) => s.task === task) + 1}`;
  engine.emit(childOf("do B"), started(), ...answer("B done"));
  engine.emit(childOf("plan A"), started("openai/gpt-5.5"), ...answer("A planned"));
  assert.equal(textOf(await first), "A planned");
  assert.equal(textOf(await second), "B done");
  const settled = feature.board.snapshot().runs;
  assert.deepEqual(settled.map((run) => run.status), ["done", "done"]);
  assert.equal(settled.find((run) => run.agent === "planner").model, "openai/gpt-5.5", "the child's model, from its events");
  assert.ok(session.status.length > 0 && session.status.every((text) => text === undefined || JSON.parse(text).version === 1), "Pi's sink got cypher.subagents.v1 snapshots");
});

test("model options: resolved against the parent's models; a bad model or level is refused before a child exists", async () => {
  const engine = fakeEngine();
  const { feature } = piParent({ engine, dir: agentsDir() });
  const launched = async (args) => {
    const before = engine.started.length;
    let answered = false;
    const reply = call(feature, { agent: "planner", task: "t", ...args }).finally(() => {
      answered = true;
      bump();
    });
    // Either a child chat starts or the call is answered without one (refused).
    await until(() => answered || engine.started.length > before, "a child chat or the refusal");
    if (engine.started.length === before) return { text: textOf(await reply) };
    const started = engine.started.at(-1);
    engine.emit(`child-${engine.started.length}`, ...answer("ok"));
    await reply;
    return { model: started.model, thinking: started.thinking };
  };
  assert.deepEqual(await launched({}), { model: undefined, thinking: "xhigh" }, "the profile's own");
  assert.deepEqual(await launched({ model: "claude-sonnet-5-5" }), { model: "anthropic/claude-sonnet-5-5", thinking: "xhigh" }, "a bare id one provider offers");
  assert.deepEqual(await launched({ model: "Anthropic/Claude-Sonnet-5-5" }), { model: "anthropic/claude-sonnet-5-5", thinking: "xhigh" });
  assert.match((await launched({ model: "gpt-6" })).text, /several providers; use one of: openai\/gpt-6, relay\/gpt-6/);
  assert.match((await launched({ model: "nope/model" })).text, /^Unknown model "nope\/model"\. Available: anthropic\/claude-sonnet-5-5/);
  assert.deepEqual(await launched({ thinking: "HIGH" }), { model: "anthropic/claude-opus-5-5", thinking: "high" }, "thinking only: the parent's model beside it");
  assert.match((await launched({ thinking: "huge" })).text, /^Unknown thinking level "huge"/);
  assert.deepEqual(await launched({}), { model: undefined, thinking: "xhigh" }, "an override never rewrites the profile");
  // Without a registry (the Claude runtime): provider/model as given.
  const bare = subagents({ agentDirs: () => [agentsDir()], deliver: () => {}, connect: engine.connect });
  assert.equal(textOf(await bare.tool.handler({ agent: "actor", task: "t", model: "gpt-6" }, { toolUseId: "x" })), 'Model "gpt-6" must be given as provider/model.');
});

test("a background run on a Pi parent: the call returns at once; the result reaches the idle parent as pi-agent-squad's steer, once", async () => {
  const engine = fakeEngine();
  const { feature, session } = piParent({ engine, dir: agentsDir(), mint: () => "0123456789abcdef" });
  const reply = await call(feature, { agent: "actor", task: "long job", async: true }, "call-bg");
  assert.equal(textOf(reply), "Started background subagent actor at address actor#01234567 (run 01234567). Send messages to that address to reach this exact process; the logical name actor resolves to the newest active run.");
  assert.deepEqual(reply.details, { mode: "async", runId: "0123456789abcdef", address: "actor#01234567" });
  await until(() => taskStates(session.branch).get("0123456789abcdef")?.status === "running", "running, with its child chat");
  assert.equal(engine.started[0].mode, "async");
  assert.equal(taskStates(session.branch).get("0123456789abcdef").childChatId, "child-1");
  assert.equal(feature.board.snapshot().runs[0].childChatId, "child-1");
  // The parent's turn ended long ago; the child finishes now.
  engine.emit("child-1", started(), ...answer("all done"));
  await until(() => session.sent.length === 1, "the result");
  assert.equal(session.sent[0].text, "[background subagent done] Subagent actor done (run 01234567)\n\n--- result ---\nall done");
  assert.deepEqual({ ...session.sent[0].details, elapsedMs: 0 }, { agent: "actor", address: "actor#01234567", status: "done", body: "all done", elapsedMs: 0, runId: "0123456789abcdef", deliveryId: "agent-squad-result:0123456789abcdef" });
  await until(() => taskStates(session.branch).get("0123456789abcdef").resultInjected === true, "recorded as handed over once Pi had it");
  assert.equal(feature.board.snapshot().runs[0].status, "done");
  assert.match(feature.statusText(), /Completed:\n- actor#01234567 · result delivered · run 01234567\n  long job/);
});

test("the outbox on Pi: the parent's process ends while the child works; the next process watches it again and delivers once", async () => {
  const engine = fakeEngine();
  const dir = agentsDir();
  const session = piSession();
  const first = piParent({ engine, dir, session, mint: () => "fedcba9876543210" });
  await call(first.feature, { agent: "actor", task: "job", async: true });
  await until(() => taskStates(session.branch).get("fedcba9876543210")?.status === "running", "running");
  first.feature.shutdown(); // Pi's session_shutdown: the parked parent closed (idle), the child lives on
  // Barrier: shutdown aborts the watch; an interrupt would be a QueueCommand on the fake client,
  // a promise chain with no timer of its own (watchChild returns on abort).
  await drain();
  assert.deepEqual(engine.queued, [], "the child chat is not interrupted: only the watch ends");
  engine.emit("child-1", started(), ...answer("finished while nobody watched"));
  // Barrier: a live watch would yield these events and deliver through promise chains only.
  await drain();
  assert.deepEqual(session.sent, [], "nobody watching, nothing delivered");
  assert.equal(taskStates(session.branch).get("fedcba9876543210").status, "running", "not given up as interrupted: the child chat lives on");

  const second = piParent({ engine, dir, session });
  await second.feature.recover();
  assert.equal(session.sent.length, 1);
  assert.match(session.sent[0].text, /^\[background subagent done\] Subagent actor done \(run fedcba98\)\n\n--- result ---\nfinished while nobody watched$/);
  assert.deepEqual(engine.watches, ["child-1", "child-1"], "watched again from the child's journal");
  await until(() => taskStates(session.branch).get("fedcba9876543210").resultInjected === true, "handed over");

  const third = piParent({ engine, dir, session });
  await third.feature.recover();
  assert.equal(session.sent.length, 1, "not delivered twice");
  assert.equal(engine.watches.length, 2, "a delivered run is not watched again");
});

test("the outbox on Pi: a result Pi already took before the process died is recorded, not sent again; pi-agent-squad's own records are read", async () => {
  const engine = fakeEngine();
  const session = piSession();
  const owed = (runId, extra) => ({ version: 1, runId, address: `actor#${runId.slice(0, 8)}`, agent: "actor", task: "x", cwd: "/x", readOnly: false, mode: "async", startedAt: 1, updatedAt: 2, endedAt: 2, ownerRuntimeId: "gone", ...extra });
  // Written by pi-agent-squad 0.9.0: completed and owed; one already in the branch; one running without a child chat.
  session.branch.push(
    { type: "custom", customType: TASK_STATE_ENTRY, data: owed("aaaaaaaa1", { status: "completed", resultSummary: "the old squad's result", deliveryId: "agent-squad-result:aaaaaaaa1", resultInjected: false }) },
    { type: "custom", customType: TASK_STATE_ENTRY, data: owed("bbbbbbbb2", { status: "completed", resultSummary: "taken", deliveryId: "agent-squad-result:bbbbbbbb2", resultInjected: false }) },
    { type: "custom_message", customType: BACKGROUND_EVENT_TYPE, content: "…", details: { deliveryId: "agent-squad-result:bbbbbbbb2", runId: "bbbbbbbb2", agent: "actor", address: "actor#bbbbbbbb", status: "done" } },
    { type: "custom", customType: TASK_STATE_ENTRY, data: { ...owed("cccccccc3", { status: "running", childSessionFile: "/tmp/old.jsonl" }), endedAt: undefined } },
  );
  const { feature } = piParent({ engine, dir: agentsDir(), session });
  await feature.recover();
  assert.deepEqual(session.sent.map((message) => message.text), ["[background subagent done] Subagent actor done (run aaaaaaaa)\n\n--- result ---\nthe old squad's result"]);
  const states = taskStates(session.branch);
  assert.equal(states.get("bbbbbbbb2").resultInjected, true, "already in the chat: recorded only");
  assert.equal(states.get("cccccccc3").status, "interrupted", "no child chat to watch");
  assert.deepEqual(engine.watches, []);
  assert.match(feature.statusText(), /Interrupted:\n- actor#cccccccc · runtime ended before completion · Owning runtime ended before the subagent's chat was created\.\n  Retry: \/subagent-retry cccccccc3/);
});

test("the outbox on Pi: a run watched again still ends at its recorded time limit; its child is stopped and the timeout is owed", async () => {
  const engine = fakeEngine();
  const session = piSession();
  const now = Date.now();
  // Recorded by a process that ended: running in its child chat, its limit 40 ms away.
  engine.journals.set("child-slow", { events: [], wakers: [] });
  session.branch.push({
    type: "custom",
    customType: TASK_STATE_ENTRY,
    data: { version: 1, runId: "dddddddd4", address: "actor#dddddddd", agent: "actor", task: "slow job", cwd: "/x", readOnly: false, mode: "async", status: "running", childChatId: "child-slow", startedAt: now - 60_000, updatedAt: now - 60_000, timeoutAt: now + 40, ownerRuntimeId: "gone" },
  });
  const { feature } = piParent({ engine, dir: agentsDir(), session });
  const recovering = feature.recover();
  await until(() => session.sent.length === 1, "the timeout, owed to the parent");
  await recovering;
  assert.deepEqual(engine.watches, ["child-slow"], "watched again");
  assert.deepEqual(engine.queued, [{ chatId: "child-slow", command: { kind: "interrupt" } }], "the child's turn is stopped, as the first process would have");
  const state = taskStates(session.branch).get("dddddddd4");
  assert.equal(state.status, "cancelled");
  assert.match(state.error, /timed out after 60s/);
  assert.match(session.sent[0].text, /timed out after 60s/);
});

test("a failed background run is owed too; /subagent-retry starts it again with its record's task and cwd", async () => {
  const engine = fakeEngine();
  let n = 0;
  const { feature, session } = piParent({ engine, dir: agentsDir(), mint: () => `run000000${++n}` });
  await call(feature, { agent: "actor", task: "flaky", async: true, cwd: scratch });
  await until(() => engine.started.length === 1, "started");
  engine.emit("child-1", { type: "error", message: "rate limited" }, { type: "done", status: "errored", error: "rate limited" });
  await until(() => session.sent.length === 1, "the failure");
  assert.equal(session.sent[0].text, "[background subagent error] actor (run run00000): rate limited");
  assert.equal(session.sent[0].details.status, "error");
  assert.deepEqual(feature.retryable().map((run) => run.runId), ["run0000001"]);
  assert.deepEqual(feature.retry("", PI_CONTEXT), { text: "Usage: /subagent-retry <runId>", level: "warning" });
  assert.equal(feature.retry("nope", PI_CONTEXT).level, "error");
  const retried = feature.retry("run0000001", PI_CONTEXT);
  assert.deepEqual(retried, { text: "Retry started at actor#run00000 (new run run00000, retry of run00000).", level: "info" });
  await until(() => engine.started.length === 2, "the retry's child chat");
  assert.equal(engine.started[1].task, "flaky");
  assert.equal(taskStates(session.branch).get("run0000002").retryOf, "run0000001");
});

test("the messaging channel: a child's message reaches the parent's chat, the parent's reply reaches the waiting child; the parent steers a running child", async () => {
  const engine = fakeEngine({
    onSteer: (chatId, prompt) => engine.emit(chatId, ...answer(`steered: ${prompt.split("\n")[2]}`)),
  });
  let n = 0;
  const { feature, session } = piParent({ engine, dir: agentsDir(), mint: () => `${++n}`.repeat(16), sessionId: `msg-${Math.random()}` });
  await call(feature, { agent: "actor", task: "work", async: true }, "call-m");
  await until(() => engine.started.length === 1, "the child");
  const root = engine.started[0].messageRoot;
  assert.ok(existsSync(root), "the channel root StartSubagent records is the one the router polls");
  engine.emit("child-1", started());

  /** One of the child's tools, run as in its own Pi process (PI_SUBAGENT_* as the engine sets them for its first run). */
  const asChild = async (runId, address, fn) => {
    const saved = { ...process.env };
    Object.assign(process.env, { PI_SUBAGENT_CHANNEL_ROOT: root, PI_SUBAGENT_RUN_ID: runId, PI_SUBAGENT_AGENT: address, PI_SUBAGENT_CHILD_INDEX: "0" });
    try {
      return await fn(childMessagingTools());
    } finally {
      for (const key of Object.keys(process.env)) if (!(key in saved)) delete process.env[key];
    }
  };
  await asChild("1111111111111111", "actor#11111111", async ([send]) => {
    const asked = send.handler({ to: "main", content: "Which branch?", wait: true, timeoutSeconds: 30 }, {});
    await until(() => session.injected.length === 1, "the message in the parent's chat");
    const message = session.injected[0];
    assert.equal(message.customType, "pi_message_request");
    assert.match(message.content, /^\[message from actor#11111111\] message_id=\S+\n\nWhich branch\?\n\nReply with the reply_message tool, using message_id=\S+\.$/);
    assert.deepEqual([message.details.from, message.details.expectsReply], ["actor#11111111", true]);
    const [, reply] = feature.messagingTools();
    assert.equal(textOf(await reply.handler({ message_id: message.details.id, content: "main" }, {})), "Replied to actor#11111111");
    assert.equal(textOf(await asked), "Reply from main:\nmain");
  });

  // The parent messages its running child: a steer into the child chat, its next answer is the reply.
  const [toChild] = feature.messagingTools();
  assert.equal(textOf(await toChild.handler({ to: "actor", content: "How far along?" }, {})), "Reply from actor:\nsteered: How far along?");
  assert.equal(engine.queued[0].command.kind, "steer");
  assert.match(engine.queued[0].command.prompt, /^You received a message from the main agent \(message id \S+\):\n\nHow far along\?/);
  assert.equal(textOf(await toChild.handler({ to: "reviewer", content: "x" }, {})), 'Failed to message reviewer: Unknown subagent "reviewer"');
  assert.equal(textOf(await toChild.handler({ to: "planner", content: "x" }, {})), 'Failed to message planner: Subagent "planner" has no active process.', "no resident processes: only live runs answer");

  // A synchronous child asking main and waiting would deadlock (main waits for it): refused, as before.
  const sync = call(feature, { agent: "planner", task: "plan" }, "call-s");
  await until(() => engine.started.length === 2, "the sync child");
  engine.emit("child-2", started());
  await asChild("2222222222222222", "planner#22222222", async ([send]) => {
    assert.match(textOf(await send.handler({ to: "main", content: "?", wait: true, timeoutSeconds: 30 }, {})), /^Reply from main:\nDeadlock prevented: planner#22222222 -> main -> planner#22222222\./);
  });
  engine.emit("child-2", ...answer("planned"));
  assert.equal(textOf(await sync), "planned");
  engine.emit("child-1", ...answer("work done"));
  await until(() => session.sent.length === 1, "the background result");
});

test("the delegation section: the guard by default, the orchestrator prompt after /orchestrate on, never twice", () => {
  assert.equal(delegationSection([], "base"), SUBAGENT_USAGE_DISABLED_GUARD);
  const on = [{ type: "custom", customType: ORCHESTRATOR_MODE_ENTRY, data: { enabled: true } }];
  const section = delegationSection(on, "base");
  assert.ok(section.startsWith(ORCHESTRATOR_PROMPT_MARKER), "pi-agent-squad's orchestrator.md, frontmatter stripped");
  assert.ok(!section.includes("name: orchestrator"));
  assert.equal(delegationSection([...on, { type: "custom", customType: ORCHESTRATOR_MODE_ENTRY, data: { enabled: false } }], "base"), SUBAGENT_USAGE_DISABLED_GUARD, "the last toggle wins");
  assert.equal(delegationSection([], `${ORCHESTRATOR_PROMPT_MARKER}\n\nfrom --append-system-prompt`), undefined);
  assert.deepEqual(orchestrateCommand("on", []).entry, { enabled: true });
  assert.deepEqual(orchestrateCommand("off", on).entry, { enabled: false });
  assert.deepEqual(orchestrateCommand(undefined, []).entry, { enabled: true }, "bare /orchestrate turns it on");
  assert.deepEqual(orchestrateCommand("status", on), { text: "Adaptive orchestration: ON (main decides whether and how to delegate; use /orchestrate off to disable automatic delegation)" });
});

test("a child never delegates further; profiles: the Runtime's built-ins, a user file wins, /subagents and /subagent-config", () => {
  assert.equal(isChildRun({ PI_SUBAGENT_ROLE: "child" }), true);
  assert.equal(isChildRun({}), false);
  const builtins = discoverAgents([bundledAgentsDir()]);
  assert.deepEqual(builtins.map((agent) => agent.name).sort(), ["actor", "planner", "reviewer"], "pi-agent-squad's three, now the Runtime's");
  assert.ok(builtins.every((agent) => agent.systemPrompt.length > 100));
  const user = join(scratch, `user-agents-${Math.random()}`);
  assert.equal(updateAgentConfig([bundledAgentsDir(), user], "planner", "model", "openai/gpt-6"), true);
  assert.equal(updateAgentConfig([bundledAgentsDir(), user], "nobody", "model", "x/y"), false);
  const planner = discoverAgents([bundledAgentsDir(), user]).find((agent) => agent.name === "planner");
  assert.equal(planner.model, "openai/gpt-6");
  assert.equal(planner.source, user, "the user's copy wins");
  assert.ok(readFileSync(join(user, "planner.md"), "utf8").includes("You are"), "the built-in's prompt kept");
  assert.match(agentsText(discoverAgents([bundledAgentsDir(), user])), /^Available subagents:\n- /);
  assert.match(agentsText(discoverAgents([bundledAgentsDir(), user])), /- planner: .* \[read-only\] \(openai\/gpt-6\) \[thinking: xhigh\] \[tools: read,bash,grep,find,ls\]/);
  assert.equal(agentsText([]), "No subagents found");
});
