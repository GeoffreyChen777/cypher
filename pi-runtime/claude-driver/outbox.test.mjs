// The background subagents' outbox (docs/design/runtimes.md §6.4, §15.9): a background run's
// result outlives the parent's driver. The run is recorded in the chat's sidecar as
// pi-agent-squad's `agent-squad-task-state` entry; the next driver of the chat (a resume)
// delivers what the chat is still owed, or watches the child chat again, and records the
// hand-over so that a later driver does not deliver it twice.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { drain, progress } from "../test-support/waits.mjs";
import { subagents, taskStates, TASK_STATE_ENTRY } from "../tools/subagent.ts";
import { Driver, transcriptDir } from "./driver.ts";

// Every fake below bumps at each of its boundaries; `until` waits for those, never for time.
const { bump, until } = progress();
const scratch = mkdtempSync(join(tmpdir(), "cypher-claude-outbox-"));

function fakeZ() {
  const chain = () => {
    const node = new Proxy(function () {}, { get: (_target, key) => (key === "then" ? undefined : () => node), apply: () => node });
    return node;
  };
  return new Proxy({}, { get: () => () => chain() });
}

function fakeSdk() {
  // `consumed`: SDK messages the driver has finished with (it asked for the next one).
  const state = { pushed: [], consumed: 0, closed: false, feed: undefined, tools: new Map() };
  const queue = [];
  let wake;
  state.feed = (...messages) => {
    queue.push(...messages);
    wake?.();
  };
  const query = ({ prompt }) => {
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
    tool: (name, _description, _shape, handler) => {
      state.tools.set(name, handler);
      return { name };
    },
    createSdkMcpServer: (options) => ({ type: "sdk", name: options.name, instance: {} }),
  };
  return { state, query, sdk };
}

/**
 * The engine: StartSubagent makes a child chat whose journal WatchAgentEvents replays from the
 * start and then follows, as `EngineRpc::watch_agent_events` does. `dead` connections never
 * answer a watch: the process that held them is gone.
 */
function fakeEngine() {
  const engine = { started: [], queued: [], journals: new Map(), watches: [] };
  engine.finish = (childChatId, events) => {
    const journal = engine.journals.get(childChatId);
    journal.events.push(...events);
    for (const wake of journal.wakers.splice(0)) wake();
    bump();
  };
  engine.connect = ({ dead = () => false } = {}) => async () => ({
    async call(method, params) {
      if (method === "StartSubagent") {
        engine.started.push(params);
        const childChatId = `child-${engine.started.length}`;
        engine.journals.set(childChatId, { events: [], wakers: [] });
        bump();
        return { childChatId };
      }
      if (method === "QueueCommand") engine.queued.push(params);
      bump();
      return {};
    },
    async *subscribe(method, params, options) {
      engine.watches.push(params.chatId);
      bump();
      const journal = engine.journals.get(params.chatId);
      let at = 0;
      while (!options?.signal?.aborted) {
        if (dead()) {
          await new Promise(() => {});
        }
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

function agentsDir() {
  const dir = join(scratch, `agents-${Math.random()}`);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "actor.md"), "---\nname: actor\ndescription: Acts\n---\nYou act.\n");
  return dir;
}

/** One driver of the chat, with the subagent tool wired as runtime.ts wires it. */
function parent({ engine, dir, configDir, dead }) {
  const sdk = fakeSdk();
  let feature;
  let recovered = Promise.resolve();
  const driver = new Driver({
    query: sdk.query,
    sdk: sdk.sdk,
    write: () => {},
    versions: { sdk: "0.3.321", cli: "2.1.321" },
    tools: async (_config, self) => {
      feature = subagents({
        agentDirs: () => [dir],
        cwd: () => self.config.cwd,
        deliver: (text) => self.deliver(text),
        store: {
          entries: () => self.chatHost?.transcript() ?? [],
          append: (type, data) => {
            self.chatHost.appendEntry(type, data);
            bump();
          },
        },
        connect: engine.connect({ dead }),
        env: { CYPHER_CHAT_ID: "parent-1" },
        messageRoot: join(scratch, "root"),
        mint: () => "0123456789abcdef",
      });
      return [feature.tool];
    },
    permissions: () => ({ async syncLevel() {}, enforcing: false, floorOnly: false, config: { judge: {} }, useHost() {}, reload() {}, setTurn() {}, async stopProxy() {} }),
    pidFile: join(scratch, `pids-${Math.random()}.jsonl`),
    exit: () => {},
    started: () => {
      recovered = feature.recover();
    },
    // As `claude-driver/subagents.ts` wires it: the driver closing ends the feature.
    closed: () => feature?.shutdown(),
  });
  const start = async (resume) => {
    await driver.handle({ type: "start", config: { cwd: scratch, configDir, ...(resume ? { resume } : {}) } });
    await driver.handle({ type: "send", uuid: `u-${Math.random()}`, text: "next" });
    const consumed = sdk.state.consumed;
    sdk.state.feed({ type: "system", subtype: "init", session_id: "sess-1", model: "claude-haiku-5-5", cwd: scratch, tools: ["Read"], slash_commands: [] });
    // Processed up to init: the sidecar is attached (the session's file is known).
    await until(() => sdk.state.consumed > consumed, "the driver to process init");
  };
  const delivered = () => sdk.state.pushed.filter((message) => String(message.message.content).startsWith("[background subagent"));
  return { driver, sdk, start, delivered, recovered: () => recovered, call: (args, id) => sdk.state.tools.get("subagent")(args, { _meta: { "claudecode/toolUseId": id }, signal: new AbortController().signal }) };
}

const sidecarStates = (configDir) =>
  taskStates(
    readFileSync(join(transcriptDir(scratch, configDir), "sess-1.cypher.jsonl"), "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line))
      .map((entry) => ({ type: "custom", customType: entry.type, data: entry.data })),
  );

test("the parent's driver closes, the child finishes, the next driver (resume) delivers the result once, and a later one does not", async () => {
  const engine = fakeEngine();
  const dir = agentsDir();
  const configDir = join(scratch, `cc-${Math.random()}`);

  // Driver 1 starts a background run, then its process ends (D9's idle close) while the child works.
  let gone = false;
  const first = parent({ engine, dir, configDir, dead: () => gone });
  await first.start();
  const reply = await first.call({ agent: "actor", task: "long job", async: true }, "toolu_bg");
  assert.match(reply.content[0].text, /^Started background subagent actor at address actor#01234567 \(run 01234567\)\./);
  await until(() => engine.started.length === 1 && sidecarStates(configDir).get("0123456789abcdef")?.status === "running", "the run recorded as running");
  const recorded = sidecarStates(configDir).get("0123456789abcdef");
  assert.equal(recorded.childChatId, "child-1");
  assert.equal(recorded.cwd, realpathSync(scratch), "the chat's cwd, as pi-agent-squad records it");
  gone = true;
  await first.driver.close();
  // Barrier: shutdown aborts the run's watch; an interrupt it sent would be a QueueCommand on the
  // fake client, a promise chain with no timer of its own (watchChild returns on abort).
  await drain();
  assert.deepEqual(engine.queued, [], "the closed driver did not interrupt the child chat");

  // The child finishes with nobody watching.
  engine.finish("child-1", [{ type: "textDelta", text: "partial " }, { type: "done", status: "completed", result: "all done" }]);
  // Barrier: a live watch would yield these events and deliver through promise chains only.
  await drain();
  assert.deepEqual(first.delivered(), [], "the closed driver delivered nothing");

  // Driver 2: the owner's next prompt resumes the chat; the result comes with it, once.
  const second = parent({ engine, dir, configDir });
  await second.start("sess-1");
  await second.recovered();
  await until(() => second.delivered().length === 1, "the recovered result");
  assert.equal(second.delivered()[0].message.content, "[background subagent done] Subagent actor done (run 01234567)\n\n--- result ---\nall done");
  assert.equal(second.delivered()[0].priority, undefined, "default priority, as any background result");
  assert.deepEqual(second.sdk.state.pushed.map((message) => message.message.content.slice(0, 11)), ["next", "[background"], "after the owner's prompt, as a steer");
  assert.deepEqual(engine.watches, ["child-1", "child-1"], "watched again from the child's journal, not taken from a record of driver 1");
  const after = sidecarStates(configDir).get("0123456789abcdef");
  assert.equal(after.status, "completed");
  assert.equal(after.deliveryId, "agent-squad-result:0123456789abcdef");
  assert.equal(after.resultSummary, "all done", "the result itself, as pi-agent-squad records it");
  assert.equal(after.resultInjected, true);
  await second.driver.close();

  // Driver 3: nothing owed any more.
  const watchesBefore = engine.watches.length;
  const third = parent({ engine, dir, configDir });
  await third.start("sess-1");
  await third.recovered();
  // recover() has returned: a delivery it owed is handed over synchronously (handOver), a watch
  // it started is in its result; one more turn closes any chain the hand-over started.
  await drain();
  assert.deepEqual(third.delivered(), [], "not delivered twice");
  assert.equal(engine.watches.length, watchesBefore, "a delivered run is not watched again");
  await third.driver.close();
});

test("a result that finished while the parent was closing is owed, and delivered once by the next driver", async () => {
  // The tool alone: the driver refuses the hand-over (closing), the next one delivers.
  const engine = fakeEngine();
  const dir = agentsDir();
  const entries = [];
  const store = { entries: () => entries, append: (type, data) => (entries.push({ type: "custom", customType: type, data }), bump()) };
  let accepting = true;
  const handed = [];
  const tool = subagents({ agentDirs: () => [dir], cwd: () => scratch, deliver: (text) => (accepting ? (handed.push(text), true) : false), store, connect: engine.connect(), env: { CYPHER_CHAT_ID: "parent-1" }, messageRoot: join(scratch, "root"), mint: () => "fedcba9876543210" }).tool;
  await tool.handler({ agent: "actor", task: "job", async: true }, { toolUseId: "toolu_x" });
  await until(() => taskStates(entries).get("fedcba9876543210")?.status === "running", "running");
  accepting = false;
  engine.finish("child-1", [{ type: "done", status: "errored", error: "boom" }]);
  await until(() => taskStates(entries).get("fedcba9876543210")?.status === "failed", "the failure recorded as owed");
  assert.equal(taskStates(entries).get("fedcba9876543210").resultInjected, false);
  assert.deepEqual(handed, []);

  const next = [];
  const again = subagents({ agentDirs: () => [dir], deliver: (text) => (next.push(text), true), store, connect: engine.connect(), env: { CYPHER_CHAT_ID: "parent-1" } });
  await again.recover();
  await again.recover();
  assert.deepEqual(next, ["[background subagent error] actor (run fedcba98): boom"]);
  assert.equal(taskStates(entries).get("fedcba9876543210").resultInjected, true);
  assert.ok(entries.every((entry) => entry.customType === TASK_STATE_ENTRY));
});

test("a run whose child chat was never made is marked interrupted, not watched or delivered", async () => {
  const engine = fakeEngine();
  const entries = [{ type: "custom", customType: TASK_STATE_ENTRY, data: { version: 1, runId: "r1", address: "actor#r1", agent: "actor", task: "x", cwd: "/x", readOnly: false, mode: "async", status: "starting", startedAt: 1, updatedAt: 1, ownerRuntimeId: "gone" } }];
  const store = { entries: () => entries, append: (type, data) => entries.push({ type: "custom", customType: type, data }) };
  const handed = [];
  const tool = subagents({ agentDirs: () => [], deliver: (text) => handed.push(text), store, connect: engine.connect() });
  await tool.recover();
  assert.deepEqual(handed, []);
  assert.equal(taskStates(entries).get("r1").status, "interrupted");
  assert.deepEqual(engine.watches, []);
});
