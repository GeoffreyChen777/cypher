// Subagents on a Claude chat, through the driver's adapter (claude-driver/subagents.ts,
// docs/design/runtimes.md §15.16), against a fake query() and a fake engine: the subagents'
// commands answered as Pi answers them (the host lists them: chat-controls-v1.json
// `nativeCommands`), `/orchestrate` taking effect from the next message, and the messaging
// channel between a Claude parent and its children, a Pi child (the tools Pi's extension
// registers in child mode) and a Claude child (a second driver in child mode).
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";

import { childMessagingTools } from "../tools/subagent-messages.ts";
import {
  agentsText,
  chatDelegationSection,
  discoverAgents,
  ORCHESTRATOR_MODE_ENTRY,
  ORCHESTRATOR_PROMPT_MARKER,
  orchestrateCommand,
  SUBAGENT_COMMANDS,
  SUBAGENT_DESCRIPTION_WITH_MESSAGING,
  SUBAGENT_USAGE_DISABLED_GUARD,
  subagents as subagentToolFactory,
} from "../tools/subagent.ts";
import { Driver, transcriptDir } from "./driver.ts";
import { claudeSubagents, DELEGATION_GIVEN_ENTRY, delegationNote } from "./subagents.ts";
import { FILE_REFERENCES } from "../features/prompt-blocks.ts";
import { progress } from "../test-support/waits.mjs";

// Every Claude chat's prompt opens with Cypher's file references (features/prompt-blocks.ts, commands.md §1.2).
const own = (append) => (append.startsWith(`${FILE_REFERENCES}\n\n`) ? append.slice(FILE_REFERENCES.length + 2) : append);

// Every fake below bumps at each of its boundaries; `until` waits for those, never for time.
const { bump, until } = progress();
const scratch = mkdtempSync(join(tmpdir(), "cypher-claude-subagents-"));
const drivers = [];
after(async () => {
  for (const driver of drivers) await driver.close();
});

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
    tool: (name, description, _shape, handler, extras) => {
      state.tools.set(name, { description, handler, extras });
      return { name };
    },
    createSdkMcpServer: (options) => ({ type: "sdk", name: options.name, instance: {} }),
  };
  return { state, query, sdk };
}

/**
 * The engine: StartSubagent makes a child chat whose journal WatchAgentEvents replays from the
 * start and then follows; QueueCommand is recorded, and a steer is answered by `onSteer` (the
 * child's reply turn).
 */
function fakeEngine({ onSteer } = {}) {
  const engine = { started: [], queued: [], journals: new Map() };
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
const startedEvent = { type: "sessionStarted", harness: "pi", model: "openai/gpt-6", tools: [], cwd: "/", sessionId: "s", assistantMessageId: "a" };
const answer = (text) => [{ type: "textDelta", text }, { type: "done", status: "completed", result: text, error: null, sessionId: "s" }];

function agentsDir() {
  const dir = join(scratch, `agents-${Math.random()}`);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "planner.md"), "---\nname: planner\ndescription: Plans\nreadonly: true\n---\nYou plan.\n");
  writeFileSync(join(dir, "actor.md"), "---\nname: actor\ndescription: Acts\n---\nYou act.\n");
  return dir;
}

/** A chat's driver with the subagents wired as runtime.ts wires them (`claudeSubagents`). */
function chat({ engine = fakeEngine(), dir = agentsDir(), env = { CYPHER_CHAT_ID: "parent-1" }, mint, messageRoot } = {}) {
  const sdk = fakeSdk();
  const out = [];
  const write = (frame) => {
    out.push(JSON.parse(JSON.stringify(frame)));
    bump();
  };
  const subagents = claudeSubagents({ agentDirs: () => [dir], write, env, connect: engine.connect, ...(mint ? { mint } : {}), ...(messageRoot ? { messageRoot } : {}) });
  const driver = new Driver({
    query: sdk.query,
    sdk: sdk.sdk,
    write,
    versions: { sdk: "0.3.321", cli: "2.1.321" },
    tools: async (config, self) => {
      // The sidecar's entries are a boundary too: a spy on the chat's host (made before the tools).
      const host = self.chatHost;
      const append = host.appendEntry.bind(host);
      host.appendEntry = (type, data) => {
        append(type, data);
        bump();
      };
      return subagents.tools(config, self);
    },
    permissions: () => ({ async syncLevel() {}, enforcing: false, floorOnly: false, config: { judge: {} }, useHost() {}, reload() {}, setTurn() {}, async stopProxy() {} }),
    pidFile: join(scratch, `pids-${Math.random()}.jsonl`),
    exit: () => {},
    started: subagents.started,
    promptSection: subagents.promptSection,
    note: subagents.note,
    command: subagents.command,
    closed: subagents.closed,
  });
  drivers.push(driver);
  const events = () => out.filter((frame) => frame.type === "event").map((frame) => frame.event).filter((event) => event.type !== "subagentStatus");
  const call = (name, args, id = `toolu_${Math.random()}`) => sdk.state.tools.get(name).handler(args, { _meta: { "claudecode/toolUseId": id }, signal: new AbortController().signal });
  return { driver, sdk, out, events, call, subagents, engine, dir };
}
const textOf = (result) => result.content.map((part) => part.text).join("");
const init = (sessionId) => ({ type: "system", subtype: "init", session_id: sessionId, model: "claude-haiku-5-5", cwd: scratch, tools: ["Read"], slash_commands: [] });
const sidecarOf = (configDir, sessionId) => join(transcriptDir(scratch, configDir), `${sessionId}.cypher.jsonl`);
const sidecarEntries = (path) =>
  readFileSync(path, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));

const turn = () => new Promise((resolve) => setImmediate(resolve));

test("subagent: two calls in flight at once (readOnlyHint), both results returned; the profile and model go to StartSubagent as given", async () => {
  const engine = fakeEngine();
  const dir = join(scratch, `agents-sync-${Math.random()}`);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "reviewer.md"), "---\nname: reviewer\ndescription: Reviews\ntools: read, grep, bash\nmodel: openai/gpt-5.5\n---\nYou review.\n");
  writeFileSync(join(dir, "actor.md"), "---\nname: actor\ndescription: Acts\n---\nYou act.\n");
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
    tools: async (_config, self) => [subagentToolFactory({ agentDirs: () => [dir], deliver: (text) => self.deliver(text), connect: engine.connect, env: { CYPHER_CHAT_ID: "parent-1" }, messageRoot: join(scratch, "root"), parentModel: () => "claude-bridge/claude-haiku-5-5" }).tool],
    permissions: () => ({ async syncLevel() {}, enforcing: false, floorOnly: false, config: { judge: {} }, useHost() {}, reload() {}, setTurn() {}, async stopProxy() {} }),
    pidFile: join(scratch, `pids-${Math.random()}.jsonl`),
    exit: () => {},
  });
  drivers.push(driver);
  const callTool = (name, args, id) => sdk.state.tools.get(name).handler(args, { _meta: { "claudecode/toolUseId": id }, signal: new AbortController().signal });
  await driver.handle({ type: "start", config: { cwd: scratch } });
  assert.deepEqual(sdk.state.tools.get("subagent").extras, { annotations: { readOnlyHint: true } });
  const first = callTool("subagent", { agent: "reviewer", task: "review A" }, "toolu_a");
  const second = callTool("subagent", { agent: "actor", task: "do B", thinking: "high" }, "toolu_b");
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
  engine.emit("child-2", { type: "sessionStarted", model: "claude-haiku-5-5" }, { type: "done", status: "completed", result: "B done" });
  engine.emit("child-1", { type: "sessionStarted" }, { type: "textDelta", text: "A " }, { type: "done", status: "completed", result: "A looks fine" });
  const [ra, rb] = await Promise.all([first, second]);
  assert.deepEqual(ra, { content: [{ type: "text", text: "A looks fine" }] });
  assert.deepEqual(rb, { content: [{ type: "text", text: "B done" }] });
  // Pi's texts for an unknown agent and a bare model id.
  // They are failures, so the call is one (round 6 step 4: an unknown agent's chip showed a green check on agy).
  const unknown = await callTool("subagent", { agent: "nobody", task: "x" }, "toolu_c");
  assert.match(unknown.content[0].text, /^Unknown subagent "nobody"\. Available: (reviewer, actor|actor, reviewer)$/);
  assert.equal(unknown.isError, true, "an unknown agent fails the call");
  const bareModel = await callTool("subagent", { agent: "actor", task: "x", model: "gpt-5.5" }, "toolu_d");
  assert.equal(bareModel.content[0].text, 'Model "gpt-5.5" must be given as provider/model.');
  assert.equal(bareModel.isError, true, "a launch it refuses fails the call");
  await driver.close();
});

test("subagent async: the call returns at once; the result reaches the parent chat later, not as the owner's words", async () => {
  const engine = fakeEngine();
  const dir = agentsDir();
  const sdk = fakeSdk();
  const driver = new Driver({
    query: sdk.query,
    sdk: sdk.sdk,
    write: () => bump(),
    versions: { sdk: "0.3.321", cli: "2.1.321" },
    tools: async (_config, self) => [subagentToolFactory({ agentDirs: () => [dir], deliver: (text) => self.deliver(text), connect: engine.connect, env: { CYPHER_CHAT_ID: "parent-1" }, messageRoot: join(scratch, "root"), mint: () => "0123456789abcdef" }).tool],
    permissions: () => ({ async syncLevel() {}, enforcing: false, floorOnly: false, config: { judge: {} }, useHost() {}, reload() {}, setTurn() {}, async stopProxy() {} }),
    pidFile: join(scratch, `pids-${Math.random()}.jsonl`),
    exit: () => {},
  });
  drivers.push(driver);
  await driver.handle({ type: "start", config: { cwd: scratch } });
  const reply = await sdk.state.tools.get("subagent").handler({ agent: "actor", task: "long job", async: true }, { _meta: { "claudecode/toolUseId": "toolu_bg" }, signal: new AbortController().signal });
  assert.deepEqual(reply, {
    content: [{ type: "text", text: "Started background subagent actor at address actor#01234567 (run 01234567). Send messages to that address to reach this exact process; the logical name actor resolves to the newest active run." }],
  });
  await until(() => engine.started.length === 1, "the child chat");
  assert.equal(engine.started[0].mode, "async");
  assert.equal(engine.started[0].toolCallId, "toolu_bg");
  assert.equal(sdk.state.pushed.length, 0);
  engine.emit("child-1", { type: "done", status: "completed", result: "all done" });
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
  const bareDriver = (promptSection) => {
    const sdk = fakeSdk();
    const driver = new Driver({
      query: sdk.query,
      sdk: sdk.sdk,
      write: () => bump(),
      versions: { sdk: "0.3.321", cli: "2.1.321" },
      tools: async () => [],
      permissions: () => ({ async syncLevel() {}, enforcing: false, floorOnly: false, config: { judge: {} }, useHost() {}, reload() {}, setTurn() {}, async stopProxy() {} }),
      pidFile: join(scratch, `pids-${Math.random()}.jsonl`),
      exit: () => {},
      promptSection,
    });
    drivers.push(driver);
    return { driver, sdk };
  };
  const section = (configDir, env) => {
    const { driver, sdk } = bareDriver((self) => chatDelegationSection(self.chatHost?.transcript() ?? [], self.config?.appendSystemPrompt ?? "", env));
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
  const orchestrating = bareDriver((self) => chatDelegationSection(self.chatHost?.transcript() ?? [], "", {}));
  await orchestrating.driver.handle({ type: "start", config: { cwd: scratch, configDir, resume: "sess-o" } });
  assert.match(own(orchestrating.sdk.state.options.systemPrompt.append), new RegExp(`^${ORCHESTRATOR_PROMPT_MARKER}`));
  assert.ok(!orchestrating.sdk.state.options.systemPrompt.append.includes(SUBAGENT_USAGE_DISABLED_GUARD));
  await orchestrating.driver.close();

  const child = section(join(scratch, `cc-${Math.random()}`), { PI_SUBAGENT_ROLE: "child" });
  await child.start();
  assert.equal(own(child.sdk.state.options.systemPrompt.append), "PROFILE", "a child never delegates further");
  await child.driver.close();
});

test("the host lists the commands the driver answers, with Pi's names and descriptions (the vector's nativeCommands)", () => {
  const vectors = JSON.parse(readFileSync(new URL("../../protocol/vectors/chat-controls-v1.json", import.meta.url), "utf8"));
  // `/compact` is Claude Code's; `/explain` and `/scripts` are chat-modes.ts's (chat-modes.test.mjs).
  const listed = vectors.nativeCommands.filter((row) => !["compact", "explain", "scripts"].includes(row.name));
  assert.deepEqual(
    listed,
    SUBAGENT_COMMANDS.filter((command) => command.answered).map(({ name, description }) => ({ name, description })),
    "Pi's get_commands gives extension commands no input hint",
  );
  assert.deepEqual(
    SUBAGENT_COMMANDS.filter((command) => !command.answered).map((command) => command.name),
    ["subagent-config"],
    "Pi's interactive menu alone stays Pi's",
  );
});

test("a Claude parent answers /subagents, /orchestrate, /subagent-status, /subagent-retry as Pi does: the turn's reply when idle, a notice while a turn runs; nothing reaches Claude Code", async () => {
  const configDir = join(scratch, `cc-${Math.random()}`);
  const { driver, sdk, events, dir, subagents } = chat();
  await driver.handle({ type: "start", config: { cwd: scratch, configDir } });
  const reply = async (text) => {
    const before = events().length;
    await driver.handle({ type: "send", uuid: `u-${Math.random()}`, text });
    // The answer is whole once its `done` (a reply turn) or its notice (while a turn runs) is out.
    await until(() => events().slice(before).some((event) => event.type === "done" || event.type === "notice"), `the answer to ${text}`);
    return events().slice(before);
  };
  const turn = (text) => [
    { type: "textDelta", text },
    { type: "done", status: "completed", result: text, error: null },
  ];
  const strip = (list) => list.map(({ sessionId: _sessionId, ...event }) => event);

  assert.deepEqual(strip(await reply("/subagents")), turn(agentsText(discoverAgents([dir]))));
  assert.match(agentsText(discoverAgents([dir])), /^Available subagents:\n- planner: Plans \[read-only\]\n- actor: Acts \[writer\]$|^Available subagents:\n- actor: Acts \[writer\]\n- planner: Plans \[read-only\]$/);
  assert.deepEqual(strip(await reply("/orchestrate status")), turn("Adaptive orchestration: OFF (subagents require an explicit user request; use /orchestrate on to restore main-agent discretion)"));
  assert.deepEqual(strip(await reply("/orchestrate on")), turn(orchestrateCommand("on", []).text));
  assert.deepEqual(strip(await reply("/orchestrate status")), turn("Adaptive orchestration: ON (main decides whether and how to delegate; use /orchestrate off to disable automatic delegation)"));
  // Recorded as Pi's command records it, in the chat's sidecar once Claude Code names the session.
  sdk.state.feed(init("sess-c"));
  await until(() => driver.chatHost.transcript().length && sidecarHas(configDir, "sess-c", ORCHESTRATOR_MODE_ENTRY), "the sidecar");
  assert.deepEqual(
    sidecarEntries(sidecarOf(configDir, "sess-c")).map(({ type, data }) => ({ type, data })),
    [{ type: ORCHESTRATOR_MODE_ENTRY, data: { enabled: true } }],
  );
  const status = subagents.feature.statusText();
  assert.equal(status, "Subagent tasks: none\n", "nothing ran yet (pi-agent-squad's text)");
  assert.deepEqual(strip(await reply("/subagent-status")), turn(status));
  assert.deepEqual(strip(await reply("/subagent-retry")), turn("Usage: /subagent-retry <runId>"), "a warning is reply text, as Pi's");
  assert.deepEqual(strip(await reply("/subagent-retry nope")), [
    { type: "error", message: 'No task "nope" exists on the current branch.' },
    { type: "done", status: "completed", result: null, error: null },
  ]);
  assert.equal(sdk.state.pushed.length, 0, "no command reached Claude Code");

  // While a turn runs: a notice, and the turn goes on.
  await driver.handle({ type: "send", uuid: "u-turn", text: "work" });
  await until(() => sdk.state.pushed.length === 1, "the prompt");
  assert.deepEqual(await reply("/orchestrate status"), [
    { type: "notice", level: "info", text: "Adaptive orchestration: ON (main decides whether and how to delegate; use /orchestrate off to disable automatic delegation)" },
  ]);
  assert.equal(sdk.state.pushed.length, 1);
  // Any other slash prompt is Claude Code's (`/compact`).
  await driver.handle({ type: "send", uuid: "u-compact", text: "/compact keep the plan" });
  await until(() => sdk.state.pushed.length === 2, "/compact");
  assert.equal(sdk.state.pushed[1].message.content, "/compact keep the plan");
  await driver.close();
});

function sidecarHas(configDir, sessionId, type) {
  try {
    return sidecarEntries(sidecarOf(configDir, sessionId)).some((entry) => entry.type === type);
  } catch {
    return false;
  }
}

test("/subagent-retry starts a failed background run again on a Claude parent, as on Pi", async () => {
  let n = 0;
  const { driver, events, call, engine } = chat({ mint: () => `${++n}`.repeat(16) });
  await driver.handle({ type: "start", config: { cwd: scratch, configDir: join(scratch, `cc-${Math.random()}`) } });
  await call("subagent", { agent: "actor", task: "flaky job", async: true }, "toolu_bg");
  await until(() => engine.started.length === 1, "the child");
  engine.emit("child-1", { type: "done", status: "errored", error: "boom" });
  await until(() => driver.chatHost.transcript().some((entry) => entry.data?.status === "failed"), "the failed run");
  const before = events().length;
  await driver.handle({ type: "send", uuid: "u-retry", text: `/subagent-retry ${"1".repeat(16)}` });
  await until(() => engine.started.length === 2, "the retry's child");
  // The failure's own hand-over may land first: the retry's answer is a reply or (in the result's turn) a notice.
  const retried = () => events().slice(before).find((event) => (event.type === "textDelta" || event.type === "notice") && /^Retry started/.test(event.text));
  await until(retried, "the retry's answer");
  const said = retried();
  assert.equal(said.text, "Retry started at actor#22222222 (new run 22222222, retry of 11111111).");
  assert.equal(engine.started[1].prompt ?? engine.started[1].task, engine.started[0].prompt ?? engine.started[0].task);
  await driver.close();
});

test("/orchestrate on a Claude chat takes effect from its next message, as on Pi: a note with the section now in force; recorded, so a later driver knows what the model was told", async () => {
  const configDir = join(scratch, `cc-${Math.random()}`);
  const first = chat();
  await first.driver.handle({ type: "start", config: { cwd: scratch, configDir } });
  assert.ok(first.sdk.state.options.systemPrompt.append.endsWith(SUBAGENT_USAGE_DISABLED_GUARD), "the guard at start");
  await first.driver.handle({ type: "send", uuid: "u-1", text: "hello" });
  await until(() => first.sdk.state.pushed.length === 1, "the first prompt");
  assert.equal(first.sdk.state.pushed[0].message.content, "hello", "nothing changed: no note");
  first.sdk.state.feed(init("sess-o"), { type: "result", subtype: "success", is_error: false, result: "hi", session_id: "sess-o", user_message_uuids: ["u-1"] });
  await until(() => sidecarHas(configDir, "sess-o", DELEGATION_GIVEN_ENTRY), "the section given recorded");

  await first.driver.handle({ type: "send", uuid: "u-2", text: "/orchestrate on" });
  await first.driver.handle({ type: "send", uuid: "u-3", text: "plan the release" });
  await until(() => first.sdk.state.pushed.length === 2, "the next prompt");
  const [note, prompt] = first.sdk.state.pushed[1].message.content;
  assert.deepEqual(prompt, { type: "text", text: "plan the release" });
  assert.equal(note.text, delegationNote(true));
  assert.match(note.text, /^<system-reminder>\nThe owner turned adaptive orchestration on \(\/orchestrate on\) for this chat\. The section below replaces the Subagent Usage Policy in your system prompt from now on\.\n\n# You are the Orchestrator/);
  assert.ok(note.text.endsWith("\n</system-reminder>"));
  assert.deepEqual(first.driver.conversation.at(-1), { type: "message", message: { role: "user", content: "plan the release" } }, "the judge reads the owner's words only");
  await first.driver.handle({ type: "send", uuid: "u-4", text: "go on" });
  await until(() => first.sdk.state.pushed.length === 3, "a later prompt");
  assert.equal(first.sdk.state.pushed[2].message.content, "go on", "told once");

  // Off again, and the driver closes before another message: the next driver of the chat starts
  // with the guard and, since the model was last told "on", tells it at the first message.
  const answered = first.events().length;
  await first.driver.handle({ type: "send", uuid: "u-5", text: "/orchestrate off" });
  // Recorded before it is answered (the command's reply, a notice while the turn runs).
  await until(() => first.events().slice(answered).some((event) => event.type === "done" || event.type === "notice"), "the answer to /orchestrate off");
  await first.driver.close();
  const second = chat();
  await second.driver.handle({ type: "start", config: { cwd: scratch, configDir, resume: "sess-o" } });
  assert.ok(second.sdk.state.options.systemPrompt.append.endsWith(SUBAGENT_USAGE_DISABLED_GUARD));
  await second.driver.handle({ type: "send", uuid: "u-6", text: "status?" });
  await until(() => second.sdk.state.pushed.length === 1, "the resumed prompt");
  assert.equal(second.sdk.state.pushed[0].message.content[0].text, delegationNote(false));
  assert.match(delegationNote(false), /orchestration off \(\/orchestrate off\).*replaces the orchestrator instructions/);
  assert.ok(delegationNote(false).includes(SUBAGENT_USAGE_DISABLED_GUARD));
  await second.driver.close();
  assert.deepEqual(
    sidecarEntries(sidecarOf(configDir, "sess-o"))
      .filter((entry) => entry.type === DELEGATION_GIVEN_ENTRY || entry.type === ORCHESTRATOR_MODE_ENTRY)
      .map(({ type, data }) => [type, data.orchestrate ?? data.enabled]),
    [
      [DELEGATION_GIVEN_ENTRY, false],
      [ORCHESTRATOR_MODE_ENTRY, true],
      [DELEGATION_GIVEN_ENTRY, true],
      [ORCHESTRATOR_MODE_ENTRY, false],
      [DELEGATION_GIVEN_ENTRY, false],
    ],
  );

  // A resumed chat whose sidecar says "on" starts with the orchestrator prompt and needs no note.
  const third = chat();
  writeFileSync(sidecarOf(configDir, "sess-on"), `${JSON.stringify({ type: ORCHESTRATOR_MODE_ENTRY, data: { enabled: true } })}\n`);
  await third.driver.handle({ type: "start", config: { cwd: scratch, configDir, resume: "sess-on" } });
  assert.match(own(third.sdk.state.options.systemPrompt.append), new RegExp(`^${ORCHESTRATOR_PROMPT_MARKER}`));
  await third.driver.handle({ type: "send", uuid: "u-7", text: "hi" });
  await until(() => third.sdk.state.pushed.length === 1, "the prompt");
  assert.equal(third.sdk.state.pushed[0].message.content, "hi");
  await third.driver.close();
});

/** A child chat's process: its env (as the engine sets it for the first run) in process.env while `fn` runs. */
async function asChild(root, runId, address, fn) {
  const saved = { ...process.env };
  Object.assign(process.env, { PI_SUBAGENT_ROLE: "child", PI_SUBAGENT_CHANNEL_ROOT: root, PI_SUBAGENT_RUN_ID: runId, PI_SUBAGENT_AGENT: address, PI_SUBAGENT_CHILD_INDEX: "0" });
  try {
    return await fn();
  } finally {
    for (const key of Object.keys(process.env)) if (!(key in saved)) delete process.env[key];
  }
}

/** The parent's model answering a routed message: `reply_message` with the id the note names. */
async function answerAsParent(parent, from, content) {
  await until(() => parent.sdk.state.pushed.some((message) => String(message.message.content).startsWith(`[message from ${from}]`)), `${from}'s message in the parent's chat`);
  const pushed = parent.sdk.state.pushed.find((message) => String(message.message.content).startsWith(`[message from ${from}]`));
  const id = /message_id=(\S+)/.exec(pushed.message.content)[1];
  assert.match(pushed.message.content, new RegExp(`^\\[message from ${from.replace(/[#.]/g, "\\$&")}\\] message_id=\\S+\\n\\nWhich branch\\?\\n\\nReply with the reply_message tool, using message_id=\\S+\\.$`));
  assert.equal(pushed.priority, undefined, "folded into a running turn, a turn of its own when parked; never an interrupt");
  return parent.call("reply_message", { message_id: id.replace(/\.$/, ""), content });
}

test("messaging on a Claude parent with a Pi child: the child's send_message (wait) reaches the parent's chat and gets the parent's reply_message; the parent's send_message steers the child", async () => {
  const engine = fakeEngine({ onSteer: (chatId, prompt) => engine.emit(chatId, ...answer(`steered: ${prompt.split("\n")[2]}`)) });
  let n = 0;
  const parent = chat({ engine, mint: () => `${++n}`.repeat(16) });
  await parent.driver.handle({ type: "start", config: { cwd: scratch, configDir: join(scratch, `cc-${Math.random()}`) } });
  // The parent has the channel now: the tool says so (pi-agent-squad's sentence), and its two tools are there.
  assert.equal(parent.sdk.state.tools.get("subagent").description, SUBAGENT_DESCRIPTION_WITH_MESSAGING);
  assert.deepEqual([...parent.sdk.state.tools.keys()].sort(), ["reply_message", "send_message", "subagent"]);
  assert.equal(textOf(await parent.call("subagent", { agent: "actor", task: "work", async: true })), "Started background subagent actor at address actor#11111111 (run 11111111). Send messages to that address to reach this exact process; the logical name actor resolves to the newest active run.");
  await until(() => engine.started.length === 1, "the child");
  const root = engine.started[0].messageRoot;
  engine.emit("child-1", startedEvent);

  // The Pi child: the tools Pi's extension registers in child mode (extensions/cypher-subagents.ts).
  await asChild(root, "1111111111111111", "actor#11111111", async () => {
    const [send] = childMessagingTools();
    const asked = send.handler({ to: "main", content: "Which branch?", wait: true, timeoutSeconds: 30 }, {});
    assert.equal(textOf(await answerAsParent(parent, "actor#11111111", "main")), "Replied to actor#11111111");
    assert.equal(textOf(await asked), "Reply from main:\nmain");
  });
  assert.deepEqual(parent.driver.conversation, [], "a child's message is not the owner's words");

  // The parent messages its running child: a steer into the child chat, the child's next answer is the reply.
  assert.equal(textOf(await parent.call("send_message", { to: "actor", content: "How far along?" })), "Reply from actor:\nsteered: How far along?");
  assert.equal(engine.queued[0].chatId, "child-1");
  assert.match(engine.queued[0].command.prompt, /^You received a message from the main agent \(message id \S+\):\n\nHow far along\?/);
  assert.equal(textOf(await parent.call("send_message", { to: "planner", content: "x" })), 'Failed to message planner: Subagent "planner" has no active process.');

  // A synchronous child asking main and waiting would deadlock (main waits for it): refused, as on Pi.
  const sync = parent.call("subagent", { agent: "planner", task: "plan" });
  await until(() => engine.started.length === 2, "the sync child");
  engine.emit("child-2", startedEvent);
  await asChild(root, "2222222222222222", "planner#22222222", async () => {
    const [send] = childMessagingTools();
    assert.match(textOf(await send.handler({ to: "main", content: "?", wait: true, timeoutSeconds: 30 }, {})), /^Reply from main:\nDeadlock prevented: planner#22222222 -> main -> planner#22222222\./);
  });
  engine.emit("child-2", ...answer("planned"));
  assert.equal(textOf(await sync), "planned");

  // The driver closes: the channel ends with it (the tool refuses new runs, as Pi's after session_shutdown).
  await parent.driver.close();
  assert.match(textOf(await parent.subagents.feature.tool.handler({ agent: "actor", task: "x" }, {})), /shutting down/);
});

test("messaging on a Claude parent with a Claude child: the child's driver offers Pi's child messaging tools (no subagent, no section); its send_message (wait) gets the parent's reply", async () => {
  const engine = fakeEngine();
  const parent = chat({ engine, mint: () => "3".repeat(16) });
  await parent.driver.handle({ type: "start", config: { cwd: scratch, configDir: join(scratch, `cc-${Math.random()}`) } });
  await parent.call("subagent", { agent: "actor", task: "work", async: true });
  await until(() => engine.started.length === 1, "the child");
  const root = engine.started[0].messageRoot;
  engine.emit("child-1", startedEvent);

  await asChild(root, "3333333333333333", "actor#33333333", async () => {
    const child = chat({ engine, env: { ...process.env } });
    // As the engine starts it: the profile's tools with the messaging trio (crates/harness claude spawn).
    await child.driver.handle({ type: "start", config: { cwd: scratch, configDir: join(scratch, `cc-${Math.random()}`), appendSystemPrompt: "You act.", tools: ["mcp__cypher__send_message", "mcp__cypher__read_inbox", "mcp__cypher__reply_message"] } });
    assert.equal(child.subagents.child, true);
    assert.deepEqual([...child.sdk.state.tools.keys()], ["send_message", "read_inbox", "reply_message"]);
    assert.deepEqual(
      [...child.sdk.state.tools.values()].map((tool) => tool.description),
      childMessagingTools().map((tool) => tool.description),
      "the very tools Pi registers in a child",
    );
    assert.equal(child.sdk.state.options.systemPrompt.append.includes(SUBAGENT_USAGE_DISABLED_GUARD), false, "a child never delegates further");
    const asked = child.call("send_message", { to: "main", content: "Which branch?", wait: true, timeoutSeconds: 30 });
    assert.equal(textOf(await answerAsParent(parent, "actor#33333333", "release/1.2")), "Replied to actor#33333333");
    assert.equal(textOf(await asked), "Reply from main:\nrelease/1.2");
    assert.equal(textOf(await child.call("read_inbox", {})), "Inbox is empty.", "the waiting call took its reply");
    // The subagents' commands are a parent's: a child passes them to Claude Code, as Pi's child (which registers none).
    await child.driver.handle({ type: "send", uuid: "u-c", text: "/subagents" });
    await until(() => child.sdk.state.pushed.length === 1, "the prompt");
    assert.equal(child.sdk.state.pushed[0].message.content, "/subagents");
    await child.driver.close();
  });
  await parent.driver.close();
});
