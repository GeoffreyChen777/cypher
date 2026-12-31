// The Claude driver against a fake query(): send (uuid, idempotent), steer → Steered,
// interrupt → Done interrupted (and the 5 s fallback), resume, ask → policyAsk → answer (and
// withdrawn), tool progress, the options it sets, a stray init tool, bash process groups and
// the pid file (docs/design/runtimes.md §2, §3, §5.2, §6.2, §6.3).
import assert from "node:assert/strict";
import { createReadStream, existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { writeFile } from "node:fs/promises";
import { execFileSync } from "node:child_process";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { mock, test } from "node:test";

import { askUserTool, FREEFORM_SENTINEL } from "../tools/ask-user.ts";
import { Driver, judgeModel, transcriptDir } from "./driver.ts";
import { ProcessGroups } from "./pgroups.ts";
import { FILE_REFERENCES } from "../features/prompt-blocks.ts";
import { FAILURE_LIMIT_MS, progress } from "../test-support/waits.mjs";

const { bump, until } = progress();
const tick = () => new Promise((resolve) => setImmediate(resolve));
const scratch = mkdtempSync(join(tmpdir(), "cypher-claude-driver-test-"));

/** A named pipe: `closedByAll` resolves to `{ ended }`, which resolves once every writer has closed it. */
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

/** A chainable stand-in for zod: every call returns another. */
function fakeZ() {
  const chain = () => {
    const node = new Proxy(function () {}, { get: (_target, key) => (key === "then" ? undefined : () => node), apply: () => node });
    return node;
  };
  return new Proxy({}, { get: () => () => chain() });
}

/** A fake Agent SDK query: records what the driver pushes, yields what the test feeds. */
function fakeSdk() {
  const state = { options: undefined, pushed: [], consumed: 0, interrupts: 0, closed: false, feed: undefined, tools: new Map() };
  const queue = [];
  let wake;
  const iterator = {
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
  };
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
      [Symbol.asyncIterator]: () => iterator[Symbol.asyncIterator](),
      async interrupt() {
        state.interrupts++;
      },
      close() {
        state.closed = true;
        wake?.();
      },
      async applyFlagSettings(settings) {
        state.flags = settings;
      },
    };
  };
  const sdk = {
    z: fakeZ(),
    tool: (name, description, shape, handler, extras) => {
      state.tools.set(name, { handler, extras });
      return { name };
    },
    createSdkMcpServer: (options) => ({ type: "sdk", name: options.name, instance: {} }),
  };
  return { state, query, sdk };
}

/** Permissions as far as the Claude host adapter reaches them for a WebFetch: an owner question. */
function fakePermissions() {
  return {
    async syncLevel() {},
    enforcing: true,
    floorOnly: false,
    config: { tools: { overrides: {}, mcp: "elevate" }, judge: {} },
    async gateTool() {
      return undefined;
    },
    async requestToolUse(name, _input, host) {
      const answer = await host.ui.select(`Allow the ${name} tool?\n\nTool: ${name}\ncypher-permission: {"kind":"tool","toolCallId":"${host.toolCallId}"}`, ["Allow once", "Deny"]);
      return answer === "Allow once" ? { ok: true } : { ok: false, reason: `Permission denied: the user denied ${name}.` };
    },
    useHost() {},
    reload() {},
    setTurn() {},
    async stopProxy() {},
  };
}

const progressTool = {
  name: "bash",
  label: "bash",
  description: "run",
  parameters: { type: "object", properties: { command: { type: "string" } }, required: ["command"] },
  async handler(args, { progress, toolUseId }) {
    progress?.({ content: [{ type: "text", text: "" }] });
    progress?.({ content: [{ type: "text", text: "line 1\n" }] });
    progress?.({ content: [{ type: "text", text: "line 1\n" }] });
    progress?.({ content: [{ type: "text", text: "line 1\nline 2\n" }] });
    return { content: [{ type: "text", text: `ran ${args.command} as ${toolUseId}` }], structuredContent: { output: "x", exit_code: 0 }, details: { cypherPermissions: { outcome: "outside", scope: "once", rule: "git push" } } };
  },
};

function harness(overrides = {}) {
  const sdk = fakeSdk();
  const out = [];
  let n = 0;
  const driver = new Driver({
    query: sdk.query,
    sdk: sdk.sdk,
    write: (frame) => {
      out.push(JSON.parse(JSON.stringify(frame)));
      bump();
    },
    versions: { sdk: "0.3.321", cli: "2.1.321" },
    tools: async () => [progressTool],
    permissions: () => fakePermissions(),
    mint: () => `m${++n}`,
    pidFile: join(scratch, `pids-${Math.random()}.jsonl`),
    exit: (code) => out.push({ type: "exit", code }),
    interruptFallbackMs: 50,
    ...overrides,
  });
  const events = (type) => out.filter((frame) => frame.type === "event" && (!type || frame.event.type === type)).map((frame) => frame.event);
  return { driver, sdk, out, events };
}

const init = (extra = {}) => ({ type: "system", subtype: "init", session_id: "sess-1", model: "claude-haiku-5-5", cwd: "/w", tools: ["Read", "Glob", "WebSearch", "WebFetch", "TodoWrite", "Artifact", "mcp__cypher__bash"], slash_commands: ["compact"], ...extra });
const result = (extra = {}) => ({ type: "result", subtype: "success", is_error: false, result: "ok", session_id: "sess-1", ...extra });

test("ready, then start sets the options §3 asks for", async () => {
  const { driver, sdk, out } = harness();
  driver.ready();
  assert.deepEqual(out[0], { type: "ready", wire: { major: 1, minor: 0 }, driver: "0.1.0", sdk: "0.3.321", cli: "2.1.321" });
  await driver.handle({ type: "start", config: { cwd: "/w", model: "claude-haiku-5-5", reasoning: "high", fastMode: false, appendSystemPrompt: "ADDENDUM", mcpServers: { github: { type: "stdio", command: "gh-mcp" } } } });
  const options = sdk.state.options;
  assert.deepEqual(options.tools, ["Read", "Glob", "WebSearch", "WebFetch", "TodoWrite", "Artifact"]);
  for (const name of ["Bash", "Edit", "Write", "Grep", "Agent", "Task", "mcp__claude-artifacts__db_write", "mcp__claude-artifacts__read_comments", "mcp__claude-artifacts__watch", "mcp__claude-artifacts__declare_capabilities"]) assert.ok(options.disallowedTools.includes(name), name);
  for (const name of ["ArtifactComments", "ArtifactData"]) assert.ok(options.disallowedTools.includes(name), `${name}: CLI 2.1.346 still offers it signed out`);
  assert.ok(!options.disallowedTools.includes("mcp__claude-artifacts__publish_files"));
  assert.deepEqual(Object.keys(options.mcpServers).sort(), ["cypher", "github"]);
  assert.deepEqual(options.settingSources, []);
  assert.deepEqual(options.settings, { disableClaudeAiConnectors: true, fastMode: false });
  assert.deepEqual(options.extraArgs, { "thinking-display": "summarized" }, "thinking text is not omitted");
  assert.equal(options.env.ENABLE_CLAUDEAI_MCP_SERVERS, "false");
  assert.equal(options.env.CLAUDE_CODE_ARTIFACT, "1");
  assert.equal(options.env.CLAUDE_CODE_ARTIFACT_DELETE, "1");
  assert.equal(options.env.CLAUDE_CODE_ENABLE_TASKS, "false", "TodoWrite (the live plan), not the CLI's Task tools");
  assert.equal(options.env.PATH, process.env.PATH, "env is the driver's own plus the switches");
  assert.equal(options.includePartialMessages, true);
  assert.equal(options.systemPrompt.type, "preset");
  assert.equal(options.systemPrompt.preset, "claude_code");
  assert.ok(options.systemPrompt.append.startsWith(`${FILE_REFERENCES}\n\nADDENDUM`));
  assert.equal(options.effort, "high");
  assert.equal(options.model, "claude-haiku-5-5");
  assert.equal(typeof options.canUseTool, "function");
  assert.equal(options.hooks.PreToolUse.length, 1);
  assert.equal(options.resume, undefined);
  driver.close();
});

test("the CLI's Task tools stay off even when the driver's own env turns them on", async () => {
  const before = process.env.CLAUDE_CODE_ENABLE_TASKS;
  process.env.CLAUDE_CODE_ENABLE_TASKS = "true";
  try {
    const { driver, sdk } = harness();
    driver.ready();
    await driver.handle({ type: "start", config: { cwd: "/w", model: "claude-haiku-5-5" } });
    assert.equal(sdk.state.options.env.CLAUDE_CODE_ENABLE_TASKS, "false");
    driver.close();
  } finally {
    if (before === undefined) delete process.env.CLAUDE_CODE_ENABLE_TASKS;
    else process.env.CLAUDE_CODE_ENABLE_TASKS = before;
  }
});

test("a user server named cypher is refused", async () => {
  const { driver, events } = harness();
  await driver.handle({ type: "start", config: { cwd: "/w", mcpServers: { cypher: {} } } });
  assert.deepEqual(events().map((event) => event.type), ["error", "done"]);
});

test("send pushes an SDKUserMessage with Cypher's uuid, once; init → SessionStarted; result → Done", async () => {
  const { driver, sdk, events } = harness();
  await driver.handle({ type: "start", config: { cwd: "/w" } });
  await driver.handle({ type: "send", uuid: "u-1", text: "hello", attachments: [] });
  await driver.handle({ type: "send", uuid: "u-1", text: "hello", attachments: [] });
  await tick();
  assert.equal(sdk.state.pushed.length, 1);
  assert.deepEqual(sdk.state.pushed[0], { type: "user", message: { role: "user", content: "hello" }, parent_tool_use_id: null, uuid: "u-1" });
  sdk.state.feed(init(), { type: "command_lifecycle", command_uuid: "u-1", state: "started" }, result({ user_message_uuids: ["u-1"] }));
  await tick();
  await tick();
  assert.deepEqual(events().map((event) => event.type), ["sessionStarted", "availableCommands", "done"]);
  assert.equal(events("sessionStarted")[0].harness, "claude-code");
  // What Pi's tool factories read (bash exports PI_SESSION_ID from it).
  const context = driver.checkedChat().factoryContext;
  assert.equal(context.sessionManager.getSessionId(), "sess-1");
  assert.match(context.sessionManager.getSessionFile(), /projects\/-w\/sess-1\.jsonl$/);
  // Pi's read checks `model.input` on every call (a model without it made scripts' read throw).
  assert.deepEqual(context.model, { provider: "claude-code", id: "claude-haiku-5-5", input: ["text", "image"] });
  assert.deepEqual(events("done")[0], { type: "done", status: "completed", result: "ok", error: null, sessionId: "sess-1" });
  // A parked chat's next send: a new push, and Steered when CC starts it.
  await driver.handle({ type: "send", uuid: "u-2", text: "again" });
  sdk.state.feed({ type: "command_lifecycle", command_uuid: "u-2", state: "started" });
  await tick();
  await tick();
  assert.equal(sdk.state.pushed.length, 2);
  assert.deepEqual(events("steered"), [{ type: "steered", assistantMessageId: "m1", nextAssistantMessageId: "m2" }]);
  driver.close();
});

test("a steer mid-turn is pushed at default priority; Steered on its started; image attachments inline", async () => {
  const { driver, sdk, events } = harness();
  const image = join(scratch, "shot.png");
  (await import("node:fs")).writeFileSync(image, Buffer.from([0x89, 0x50, 0x4e, 0x47]));
  await driver.handle({ type: "start", config: { cwd: "/w" } });
  await driver.handle({ type: "send", uuid: "first", text: "run it" });
  sdk.state.feed(init(), { type: "command_lifecycle", command_uuid: "first", state: "started" });
  await driver.handle({ type: "send", uuid: "steer", text: "also this", attachments: [image, "/nope/notes.txt"] });
  await tick();
  const pushed = sdk.state.pushed[1];
  assert.equal(pushed.priority, undefined, "never priority now");
  assert.deepEqual(pushed.message.content[0], { type: "text", text: "also this" });
  assert.equal(pushed.message.content[1].type, "image");
  assert.equal(pushed.message.content[1].source.media_type, "image/png");
  sdk.state.feed({ type: "command_lifecycle", command_uuid: "steer", state: "queued" }, { type: "command_lifecycle", command_uuid: "steer", state: "started" }, result({ user_message_uuids: ["first", "steer"] }));
  await tick();
  await tick();
  assert.deepEqual(events("steered"), [{ type: "steered", assistantMessageId: "m1", nextAssistantMessageId: "m2" }]);
  assert.equal(events("done").length, 1);
  driver.close();
});

test("interrupt: Query.interrupt(), and CC's error_during_execution → Done interrupted", async () => {
  const { driver, sdk, events } = harness();
  await driver.handle({ type: "start", config: { cwd: "/w" } });
  await driver.handle({ type: "interrupt" });
  assert.equal(sdk.state.interrupts, 0, "no-op while parked");
  await driver.handle({ type: "send", uuid: "u-1", text: "long" });
  sdk.state.feed(init());
  await tick();
  await driver.handle({ type: "interrupt" });
  assert.equal(sdk.state.interrupts, 1);
  sdk.state.feed({ type: "user", message: { role: "user", content: [{ type: "text", text: "[Request interrupted by user]" }] }, parent_tool_use_id: null }, { type: "result", subtype: "error_during_execution", is_error: true, session_id: "sess-1", errors: ["x"] });
  await tick();
  await tick();
  assert.deepEqual(events("done"), [{ type: "done", status: "interrupted", result: null, error: null, sessionId: "sess-1" }]);
  assert.equal(events("error").length, 0);
  driver.close();
});

test("interrupt with no result in time ends the turn itself; the late result is swallowed", async () => {
  const { driver, sdk, events } = harness();
  await driver.handle({ type: "start", config: { cwd: "/w" } });
  await driver.handle({ type: "send", uuid: "u-1", text: "long" });
  sdk.state.feed(init());
  await tick();
  // The fallback is the driver's own timer (interruptFallbackMs, 50 here): mocked, and run out.
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    await driver.handle({ type: "interrupt" });
    assert.deepEqual(events("done"), [], "not before the fallback");
    mock.timers.tick(50);
  } finally {
    mock.timers.reset();
  }
  assert.deepEqual(events("done").map((event) => event.status), ["interrupted"]);
  sdk.state.feed({ type: "result", subtype: "error_during_execution", is_error: true, session_id: "sess-1" });
  await tick();
  await tick();
  assert.deepEqual(events("done").map((event) => event.status), ["interrupted"]);
  assert.equal(events("error").length, 0);
  driver.close();
});

test("resume: start.config.resume / resumeSessionAt / forkSession reach the query; earlier messages feed the judge", async () => {
  const history = [
    { type: "user", message: { role: "user", content: "push the release" }, parent_tool_use_id: null },
    { type: "assistant", message: { content: [{ type: "text", text: "pushing" }, { type: "tool_use", id: "t1", name: "mcp__cypher__bash", input: { command: "git push" } }] }, parent_tool_use_id: null },
    { type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "t1", content: "ok" }] }, parent_tool_use_id: null },
    { type: "user", message: { role: "user", content: [{ type: "text", text: "[Request interrupted by user]" }] }, parent_tool_use_id: null },
  ];
  const { driver, sdk } = harness({ history: async (id) => (id === "sess-0" ? history : []) });
  await driver.handle({ type: "start", config: { cwd: "/w", resume: "sess-0", resumeSessionAt: "a-uuid", forkSession: true, configDir: join(scratch, "cc") } });
  assert.equal(sdk.state.options.resume, "sess-0");
  assert.equal(sdk.state.options.resumeSessionAt, "a-uuid");
  assert.equal(sdk.state.options.forkSession, true);
  assert.equal(sdk.state.options.env.CLAUDE_CONFIG_DIR, join(scratch, "cc"));
  assert.deepEqual(driver.conversation, [
    { type: "message", message: { role: "user", content: "push the release" } },
    { type: "message", message: { role: "assistant", content: [{ type: "text", text: "pushing" }, { type: "toolCall", id: "t1", name: "bash", arguments: { command: "git push" } }] } },
  ]);
  driver.close();
});

test("a stray tool in init fails the start and closes", async () => {
  const { driver, sdk, events, out } = harness();
  await driver.handle({ type: "start", config: { cwd: "/w" } });
  await driver.handle({ type: "send", uuid: "u-1", text: "hi" });
  sdk.state.feed(init({ tools: ["Read", "mcp__claude_ai_Gmail__search"] }));
  await tick();
  await tick();
  assert.deepEqual(events().map((event) => event.type), ["error", "done"]);
  assert.ok(out.some((frame) => frame.type === "exit" && frame.code === 1));
});

test("ask: PreToolUse answers ask, canUseTool waits for policyAsk → answer; ToolResult carries the record", async () => {
  const { driver, sdk, out, events } = harness();
  await driver.handle({ type: "start", config: { cwd: "/w" } });
  const { preToolUse, canUseTool } = { preToolUse: sdk.state.options.hooks.PreToolUse[0].hooks[0], canUseTool: sdk.state.options.canUseTool };
  const hook = await preToolUse({ hook_event_name: "PreToolUse", tool_name: "WebFetch", tool_input: { url: "https://x" } }, "toolu_fetch", { signal: new AbortController().signal });
  assert.equal(hook.hookSpecificOutput.permissionDecision, "ask");
  const ask = out.find((frame) => frame.type === "policyAsk");
  assert.deepEqual(ask, {
    type: "policyAsk",
    requestId: "ask-1",
    toolUseId: "toolu_fetch",
    questions: [{ id: "ask-1", header: "Allow the WebFetch tool?", question: "Allow the WebFetch tool?\n\nTool: WebFetch", options: ["Allow once", "Deny"], multiSelect: false, permission: { kind: "tool", toolCallId: "toolu_fetch" } }],
  });
  const decided = canUseTool("WebFetch", { url: "https://x" }, { signal: new AbortController().signal, toolUseID: "toolu_fetch" });
  await driver.handle({ type: "answer", requestId: "ask-1", answers: [{ questionId: "ask-1", labels: ["Allow once"] }] });
  assert.deepEqual(await decided, { behavior: "allow", updatedInput: { url: "https://x" } });
  // A Cypher tool is allowed in the hook (its handler decides), and canUseTool for an unrouted call is denied.
  const own = await preToolUse({ hook_event_name: "PreToolUse", tool_name: "mcp__cypher__bash", tool_input: { command: "ls" } }, "toolu_bash", {});
  assert.equal(own.hookSpecificOutput.permissionDecision, "allow");
  assert.equal((await canUseTool("mcp__cypher__bash", {}, { toolUseID: "toolu_bash" })).behavior, "allow");
  assert.equal((await canUseTool("Read", {}, { toolUseID: "toolu_unknown" })).behavior, "deny");
  // The owner's Deny: canUseTool denies, the ToolResult says so.
  await preToolUse({ hook_event_name: "PreToolUse", tool_name: "WebSearch", tool_input: { query: "q" } }, "toolu_search", {});
  const denied = canUseTool("WebSearch", { query: "q" }, { toolUseID: "toolu_search" });
  await driver.handle({ type: "answer", requestId: "ask-2", answers: [{ questionId: "ask-2", labels: ["Deny"] }] });
  assert.equal((await denied).behavior, "deny");
  await driver.handle({ type: "send", uuid: "u", text: "x" });
  sdk.state.feed(init(), { type: "user", message: { content: [{ type: "tool_result", tool_use_id: "toolu_search", is_error: true, content: "Permission denied: the user denied WebSearch." }] }, parent_tool_use_id: null });
  await tick();
  await tick();
  assert.deepEqual(events("toolResult")[0].permission, { outcome: "denied" });
  driver.close();
});

test("ask withdrawn: canUseTool's signal aborts → askWithdrawn; a late answer is ignored; cancelled answer denies", async () => {
  const { driver, sdk, out } = harness();
  await driver.handle({ type: "start", config: { cwd: "/w" } });
  const preToolUse = sdk.state.options.hooks.PreToolUse[0].hooks[0];
  const canUseTool = sdk.state.options.canUseTool;
  await preToolUse({ hook_event_name: "PreToolUse", tool_name: "WebFetch", tool_input: {} }, "toolu_a", {});
  const abort = new AbortController();
  const decided = canUseTool("WebFetch", {}, { signal: abort.signal, toolUseID: "toolu_a" });
  abort.abort();
  assert.equal((await decided).behavior, "deny");
  assert.ok(out.some((frame) => frame.type === "askWithdrawn" && frame.requestId === "ask-1"));
  await driver.handle({ type: "answer", requestId: "ask-1", answers: [{ labels: ["Allow once"] }] });
  await preToolUse({ hook_event_name: "PreToolUse", tool_name: "WebFetch", tool_input: {} }, "toolu_b", {});
  const cancelled = canUseTool("WebFetch", {}, { toolUseID: "toolu_b" });
  await driver.handle({ type: "answer", requestId: "ask-2", answers: [] });
  assert.equal((await cancelled).behavior, "deny");
  driver.close();
});

test("a Cypher tool through the SDK adapter: toolUseId from extra._meta, progress → ToolProgress (empty and repeated dropped), the model gets the text (not structuredContent), its record → ToolResult.permission", async () => {
  const { driver, sdk, events } = harness();
  await driver.handle({ type: "start", config: { cwd: "/w" } });
  const bash = sdk.state.tools.get("bash");
  assert.deepEqual(bash.extras, { annotations: { readOnlyHint: false } });
  const reply = await bash.handler({ command: "git push" }, { _meta: { "claudecode/toolUseId": "toolu_push" }, signal: new AbortController().signal });
  assert.deepEqual(reply, { content: [{ type: "text", text: "ran git push as toolu_push" }] });
  assert.deepEqual(events("toolProgress"), [
    { type: "toolProgress", id: "toolu_push", output: "line 1\n" },
    { type: "toolProgress", id: "toolu_push", output: "line 1\nline 2\n" },
  ]);
  await driver.handle({ type: "send", uuid: "u", text: "x" });
  sdk.state.feed(init(), { type: "user", message: { content: [{ type: "tool_result", tool_use_id: "toolu_push", content: "ran git push\n[permissions] Ran outside the sandbox (approved once)." }] }, parent_tool_use_id: null });
  await tick();
  await tick();
  assert.deepEqual(events("toolResult"), [{ type: "toolResult", id: "toolu_push", isError: false, output: "ran git push", permission: { outcome: "outside", scope: "once", rule: "git push" } }]);
  driver.close();
});

test("level: fastMode and reasoning go to applyFlagSettings", async () => {
  const { driver, sdk } = harness();
  await driver.handle({ type: "start", config: { cwd: "/w" } });
  await driver.handle({ type: "level", fastMode: true });
  assert.deepEqual(sdk.state.flags, { fastMode: true });
  await driver.handle({ type: "level", reasoning: "low" });
  assert.deepEqual(sdk.state.flags, { effort: "low" });
  driver.close();
});

test("bash process groups: each command its own group, spawn/exit lines in the pid file; abort and timeout reap", async () => {
  const pidFile = join(scratch, "groups.jsonl");
  const reaped = [];
  const groups = new ProcessGroups({ pidFile, chatId: "chat-1", onReaped: (list) => reaped.push(...list) });
  const chunks = [];
  const ops = groups.operations("toolu_sh", "/bin/sh");
  const done = await ops.exec("echo out", scratch, { onData: (data) => chunks.push(String(data)) });
  assert.equal(done.exitCode, 0);
  assert.match(chunks.join(""), /out/);
  const lines = readFileSync(pidFile, "utf8").trim().split("\n").map((line) => JSON.parse(line));
  assert.equal(lines[0].op, "spawn");
  assert.equal(lines[0].toolUseId, "toolu_sh");
  assert.equal(lines[0].chatId, "chat-1");
  assert.equal(lines[0].pgid, lines[0].pid);
  assert.equal(typeof lines[0].startMs, "number");
  // Nothing was left running: the record closes with the call.
  assert.deepEqual(lines[1], { op: "exit", pgid: lines[0].pgid });
  assert.throws(() => process.kill(-lines[0].pgid, 0));
  const abort = new AbortController();
  // exec records the group as it spawns; spawn returns once the child runs in its own group
  // (libuv reports back only after the child's exec), so the abort below finds it.
  const running = ops.exec("sleep 30", scratch, { onData() {}, signal: abort.signal });
  assert.equal(groups.groups().length, 1);
  abort.abort();
  await assert.rejects(running, /aborted/);
  assert.equal(reaped.length, 1);
  assert.equal(reaped[0].toolUseId, "toolu_sh");
  assert.equal(reaped[0].signal, "SIGKILL");
  const timed = ops.exec("sleep 30", scratch, { onData() {}, timeout: 0.2 });
  await assert.rejects(timed, /^Error: timeout:0.2$/);
  assert.equal(groups.groups().length, 0);
});

test("close: closes CC's input and the query, reaps live groups, exits 0", async () => {
  const { driver, sdk, out } = harness();
  await driver.handle({ type: "start", config: { cwd: "/w" } });
  // Recorded and in its own group once exec has spawned it (see the abort above): close reaps it.
  const running = driver.groups.operations("toolu_long", "/bin/sh").exec("sleep 30", scratch, { onData() {} });
  assert.equal(driver.groups.groups().length, 1);
  await driver.handle({ type: "close" });
  await running.catch(() => {});
  assert.equal(sdk.state.closed, true);
  const reaped = out.find((frame) => frame.type === "reaped");
  assert.equal(reaped.groups[0].toolUseId, "toolu_long");
  assert.deepEqual(out.at(-1), { type: "exit", code: 0 });
});

test("the judge's model: a claude-bridge id names a Claude Code model; another provider's falls back to the chat's", () => {
  assert.equal(judgeModel("claude-bridge/claude-haiku-5-5"), "claude-haiku-5-5");
  assert.equal(judgeModel("openai/gpt-5.5"), undefined);
  assert.equal(judgeModel("claude-opus-5-5"), "claude-opus-5-5");
  assert.equal(judgeModel(undefined), undefined);
});

test("a child's profile tools (start config `tools`) restrict built-ins and Cypher tools; a fork resumes with forkSession + resumeSessionAt", async () => {
  const other = { ...progressTool, name: "write" };
  const { driver, sdk } = harness({ tools: async () => [progressTool, other] });
  await driver.handle({ type: "start", config: { cwd: "/w", tools: ["Read", "mcp__cypher__bash"], resume: "parent-sess", forkSession: true, resumeSessionAt: "a-7" } });
  const options = sdk.state.options;
  assert.deepEqual(options.tools, ["Read"]);
  assert.deepEqual([...sdk.state.tools.keys()], ["bash"]);
  assert.equal(options.resume, "parent-sess");
  assert.equal(options.forkSession, true);
  assert.equal(options.resumeSessionAt, "a-7");
  driver.close();
  const all = harness({ tools: async () => [progressTool, other] });
  await all.driver.handle({ type: "start", config: { cwd: "/w", tools: null } });
  assert.deepEqual(all.sdk.state.options.tools, ["Read", "Glob", "WebSearch", "WebFetch", "TodoWrite", "Artifact"]);
  assert.deepEqual([...all.sdk.state.tools.keys()].sort(), ["bash", "write"]);
  assert.equal(all.sdk.state.options.forkSession, undefined);
  all.driver.close();
});

// docs/design/commands.md §18.2: a workspace thread's list (Rust's `pi::locked_tools`, the list Pi's `--tools` gets)
// is the run's whole set: no built-in it leaves out, not even with an empty list, and only the Cypher tools it names.
test("a workspace thread's tools (start config `tools`) are its whole set, an empty list included", async () => {
  const ask = { ...progressTool, name: "ask_user" };
  const listed = { ...progressTool, name: "list_projects" };
  const { driver, sdk } = harness({ tools: async () => [progressTool, ask, listed] });
  await driver.handle({ type: "start", config: { cwd: "/w", tools: ["mcp__cypher__list_projects", "mcp__cypher__ask_user", "WebSearch", "WebFetch"] } });
  assert.deepEqual(sdk.state.options.tools, ["WebSearch", "WebFetch"]);
  assert.deepEqual([...sdk.state.tools.keys()], ["ask_user", "list_projects"]);
  driver.close();
  const none = harness({ tools: async () => [progressTool, ask, listed] });
  await none.driver.handle({ type: "start", config: { cwd: "/w", tools: [] } });
  assert.deepEqual(none.sdk.state.options.tools, []);
  assert.deepEqual([...none.sdk.state.tools.keys()], []);
  none.driver.close();
});

// docs/design/runtimes.md §15.12: one-off Claude Code runs (the engine's titles, progress
// readings, summaries) were saved as transcripts in ~/.claude/projects (≈25 in 45 min) and
// listed in `claude --resume`. A one-shot start (`persistSession: false`) keeps nothing:
// the SDK's own option, and no policy sidecar either; a chat's start persists as before (D2).
test("a one-shot start keeps nothing: persistSession false and no sidecar; a chat's start persists", async () => {
  const configDir = join(scratch, "one-shot-cc");
  const oneShot = harness();
  await oneShot.driver.handle({ type: "start", config: { cwd: "/w", configDir, persistSession: false } });
  assert.equal(oneShot.sdk.state.options.persistSession, false);
  await oneShot.driver.handle({ type: "send", uuid: "u-1", text: "Reply with ONLY a title" });
  oneShot.sdk.state.feed(init({ session_id: "one-shot-sess" }));
  await tick();
  oneShot.driver.chatHost.appendEntry("cypher-test", { x: 1 });
  assert.equal(existsSync(join(transcriptDir("/w", configDir), "one-shot-sess.cypher.jsonl")), false, "no sidecar");
  oneShot.driver.close();

  for (const persistSession of [undefined, true]) {
    const chat = harness();
    await chat.driver.handle({ type: "start", config: { cwd: "/w", configDir, ...(persistSession === undefined ? {} : { persistSession }) } });
    assert.equal(chat.sdk.state.options.persistSession, undefined, "the SDK's default: persisted");
    await chat.driver.handle({ type: "send", uuid: "u-2", text: "hi" });
    chat.sdk.state.feed(init({ session_id: `chat-sess-${persistSession}` }));
    await tick();
    chat.driver.chatHost.appendEntry("cypher-test", { x: 1 });
    assert.equal(existsSync(join(transcriptDir("/w", configDir), `chat-sess-${persistSession}.cypher.jsonl`)), true, "the chat's sidecar");
    chat.driver.close();
  }
});

test("desktopToolsModule + image pass-through: loadAppToolDescriptors loads DESKTOP_TOOL_DESCRIPTORS, sdkServer preserves text+image blocks, and restricted tools exclude them", async () => {
  const { loadAppToolDescriptors } = await import("../tools/descriptors.ts");
  const { callToolResult } = await import("../tools/sdk.ts");
  const { resultText } = await import("./mapper.ts");

  const samplePng = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
  const modPath = join(scratch, "mock-desktop-tools.mjs");
  writeFileSync(
    modPath,
    `export const DESKTOP_TOOL_DESCRIPTORS = [
  {
    name: "desktop_windows",
    label: "Desktop windows",
    description: "List windows",
    exposure: "model-only",
    parameters: { type: "object", properties: { action: { type: "string" } } },
    async handler() { return { content: [{ type: "text", text: "[]" }] }; },
  },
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

  const loaded = await loadAppToolDescriptors({ desktopToolsModule: modPath });
  assert.deepEqual(loaded.map((t) => t.name), ["desktop_windows", "desktop_screenshot"]);
  assert.deepEqual(await loadAppToolDescriptors({ desktopToolsModule: null }), []);

  // Normal local run: desktop tools register on the SDK server and preserve BOTH text & image blocks.
  const { driver, sdk } = harness({ tools: async (config) => loadAppToolDescriptors(config) });
  await driver.handle({ type: "start", config: { cwd: "/w", desktopToolsModule: modPath } });
  assert.deepEqual([...sdk.state.tools.keys()], ["desktop_windows", "desktop_screenshot"]);
  const shotTool = sdk.state.tools.get("desktop_screenshot");
  const shotReply = await shotTool.handler({ windowId: 200 }, { _meta: { "claudecode/toolUseId": "toolu_cu_1" } });
  assert.deepEqual(shotReply, {
    content: [
      { type: "text", text: "Captured window 200" },
      { type: "image", data: samplePng, mimeType: "image/png" },
    ],
  });
  // Transcript text extraction keeps only the text summary, never raw image base64.
  assert.equal(resultText(shotReply.content), "Captured window 200");
  // callToolResult also preserves isError alongside text+image blocks.
  assert.deepEqual(
    callToolResult({
      content: [
        { type: "text", text: "aborted" },
        { type: "image", data: samplePng, mimeType: "image/png" },
      ],
      isError: true,
    }),
    {
      content: [
        { type: "text", text: "aborted" },
        { type: "image", data: samplePng, mimeType: "image/png" },
      ],
      isError: true,
    },
  );
  driver.close();

  // Restricted / toolless run excludes desktop tools even if desktopToolsModule was passed.
  const restricted = harness({ tools: async (config) => loadAppToolDescriptors(config) });
  await restricted.driver.handle({
    type: "start",
    config: { cwd: "/w", desktopToolsModule: modPath, tools: ["Read", "mcp__cypher__bash"] },
  });
  assert.deepEqual([...restricted.sdk.state.tools.keys()], []);
  restricted.driver.close();

  const toolless = harness({ tools: async (config) => loadAppToolDescriptors(config) });
  await toolless.driver.handle({
    type: "start",
    config: { cwd: "/w", desktopToolsModule: modPath, tools: [] },
  });
  assert.deepEqual([...toolless.sdk.state.tools.keys()], []);
  toolless.driver.close();
});

test("Computer Use v1.2 on Claude: Mode B exposes ONLY desktop_run and SubRunner prunes older screenshots in conversation", async () => {
  const { loadAppToolDescriptors } = await import("../tools/descriptors.ts");
  const { PRUNED_SCREENSHOT_PLACEHOLDER } = await import("../tools/desktop-image-pruning.ts");
  const modPath = join(scratch, "mock-desktop-v12.mjs");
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
          { type: "image", data: "img-" + (args?.seq ?? 0), mimeType: "image/jpeg" },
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

  // Mode B ("run"): loads ONLY desktop_run, not direct desktop_screenshot.
  const modeB = harness({ tools: async (config) => loadAppToolDescriptors(config) });
  await modeB.driver.handle({
    type: "start",
    config: { cwd: "/w", desktopToolsModule: modPath, desktopMode: "run" },
  });
  assert.deepEqual([...modeB.sdk.state.tools.keys()], ["desktop_run"]);
  modeB.driver.close();

  // DesktopSubRunner: locked to desktop MCP tools (zero builtins), persistSession=false, desktopImageWindow=2.
  const sub = harness({ tools: async (config) => loadAppToolDescriptors(config) });
  await sub.driver.handle({
    type: "start",
    config: {
      cwd: "/w",
      desktopToolsModule: modPath,
      desktopMode: "direct",
      desktopImageWindow: 2,
      persistSession: false,
      tools: ["mcp__cypher__desktop_screenshot"],
    },
  });
  assert.deepEqual(sub.sdk.state.options.tools, [], "sub-runner disables all CC built-in coding tools");
  assert.equal(sub.sdk.state.options.persistSession, false);
  assert.deepEqual([...sub.sdk.state.tools.keys()], ["desktop_screenshot"]);

  const shotTool = sub.sdk.state.tools.get("desktop_screenshot");
  for (const seq of [1, 2, 3, 4]) {
    await shotTool.handler({ seq }, { _meta: { "claudecode/toolUseId": `toolu_sub_${seq}` } });
  }
  // Conversation history retains full images only for latest 2 screenshots (3 and 4); shots 1 and 2 are pruned.
  const toolResults = sub.driver.conversation.filter((entry) => entry.message?.role === "toolResult");
  assert.equal(toolResults.length, 4);
  assert.deepEqual(toolResults[0].message.content[1], { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER });
  assert.deepEqual(toolResults[1].message.content[1], { type: "text", text: PRUNED_SCREENSHOT_PLACEHOLDER });
  assert.equal(toolResults[2].message.content[1].type, "image");
  assert.equal(toolResults[2].message.content[1].data, "img-3");
  assert.equal(toolResults[3].message.content[1].type, "image");
  assert.equal(toolResults[3].message.content[1].data, "img-4");
  sub.driver.close();
});

test("ask_user: a batch with comments asks each stage as the Pi harness's question; the model reads pi-ask-user's text", async () => {
  const { driver, sdk, out } = harness({ tools: async () => [askUserTool()] });
  await driver.handle({ type: "start", config: { cwd: scratch } });
  const callTool = (name, args, id) => sdk.state.tools.get(name).handler(args, { _meta: { "claudecode/toolUseId": id }, signal: new AbortController().signal });
  const pending = callTool("ask_user", { question: "Two things", allowComment: true, questions: [{ question: "Colour?", context: "for the logo", options: ["red", { title: "blue", description: "calm" }] }, { question: "Size?", options: [{ title: "S" }, { title: "L" }], allowMultiple: true }] }, "toolu_ask");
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
  const single = callTool("ask_user", { question: "Ship?", options: ["yes", "no"], allowComment: true }, "toolu_one");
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
  const { driver, sdk } = harness({ tools: async () => [] });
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

test("bash: `sleep 30 &` survives its call (recorded, not exited), interrupt leaves it, the driver's close kills it", async () => {
  const pidFile = join(scratch, `bg-${Math.random()}.jsonl`);
  const marker = join(scratch, `bg-${Math.random()}.pid`);
  // The sleep holds this pipe open for writing until it dies: its end is the sleep's death.
  const held = fifo("bg");
  const { driver, out } = harness({ pidFile, tools: async () => [] });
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
    try {
      process.kill(sleeper, "SIGKILL");
    } catch (error) {
      if (error?.code !== "ESRCH") throw error;
    }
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
    const { driver } = harness({ pidFile, tools: async () => [] });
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
      await tick();
      mock.timers.tick(2000);
    }
    assert.deepEqual(driver.groups.background(), []);
    assert.equal(readFileSync(pidFile, "utf8").trim().split("\n").at(-1), JSON.stringify({ op: "exit", pgid: JSON.parse(readFileSync(pidFile, "utf8").split("\n")[0]).pgid }));
    await driver.close();
  } finally {
    mock.timers.reset();
  }
});
