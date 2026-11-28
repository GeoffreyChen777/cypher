// The goal tools (docs/design/commands.md §3.4): one definition, pi-goal 0.55.0's names,
// descriptions and schemas (fixtures/pi-goal-tools-0.55.0.json, dumped from pi-goal's own
// registerGoalTools), registered by the Pi adapter (extensions/cypher-goal.ts through tools/pi.ts:
// an accepted call terminates the turn) and the Claude driver's (tools/sdk.ts: the result tells
// the model to stop). Every call is the engine's `GoalTool`, which decides.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import cypherGoal from "../extensions/cypher-goal.ts";
import { GOAL_TOOL_NAMES, goalTools, STOP_NOTE } from "./goal.ts";
import { sdkServer } from "./sdk.ts";

delete process.env.CYPHER_ENGINE_CLIENT_MODULE;
delete process.env.CYPHER_ENGINE_SOCKET;
const here = dirname(fileURLToPath(import.meta.url));
const fixture = JSON.parse(readFileSync(join(here, "fixtures", "pi-goal-tools-0.55.0.json"), "utf8"));

/** A fake engine: records GoalTool calls, answers what `answer` says. */
function fakeEngine(answer = (params) => ({ text: `${params.tool} ok`, accepted: true })) {
  const calls = [];
  return {
    calls,
    engine: async () => ({
      async call(method, params) {
        calls.push({ method, params });
        return answer(params);
      },
    }),
  };
}

const sorted = (value) =>
  Array.isArray(value)
    ? value.map(sorted)
    : value && typeof value === "object"
      ? Object.fromEntries(Object.keys(value).sort().map((key) => [key, key === "required" ? [...value[key]].sort() : sorted(value[key])]))
      : value;

test("the three tools are pi-goal's, verbatim", () => {
  const tools = goalTools({ terminate: true, engine: fakeEngine().engine, env: { CYPHER_CHAT_ID: "c" } });
  assert.deepEqual(tools.map((t) => t.name), [...GOAL_TOOL_NAMES]);
  assert.equal(fixture.tools.length, 3);
  for (const [index, theirs] of fixture.tools.entries()) {
    const ours = tools[index];
    assert.equal(ours.name, theirs.name);
    assert.equal(ours.label, theirs.label);
    assert.equal(ours.description, theirs.description, ours.name);
    assert.deepEqual(sorted(ours.parameters), sorted(theirs.parameters), ours.name);
  }
});

test("a call is the engine's GoalTool for the run's chat", async () => {
  const fake = fakeEngine();
  const [complete] = goalTools({ terminate: true, engine: fake.engine, env: { CYPHER_CHAT_ID: "chat-1" } });
  const result = await complete.handler({ goal_id: "g1", summary: "done" }, { toolUseId: "t1", chat: undefined });
  assert.deepEqual(fake.calls, [{ method: "GoalTool", params: { chatId: "chat-1", tool: "goal_complete", args: { goal_id: "g1", summary: "done" }, toolUseId: "t1" } }]);
  assert.equal(result.content[0].text, "goal_complete ok");
  assert.equal(result.terminate, true, "Pi: an accepted call ends the turn");
  assert.deepEqual(result.details, { tool: "goal_complete", accepted: true, goal_id: "g1" });
});

test("a rejected call neither ends the turn nor tells the model to stop", async () => {
  const fake = fakeEngine(() => ({ text: "Goal completion rejected: goal_id does not match the active goal.", accepted: false }));
  for (const terminate of [true, false]) {
    const [complete] = goalTools({ terminate, engine: fake.engine, env: { CYPHER_CHAT_ID: "c" } });
    const result = await complete.handler({ goal_id: "old", summary: "x" }, { toolUseId: "t", chat: undefined });
    assert.equal(result.terminate, undefined);
    assert.equal(result.content[0].text, "Goal completion rejected: goal_id does not match the active goal.");
  }
});

test("without a chat or an engine the call fails as a tool error", async () => {
  const [, blocked] = goalTools({ terminate: true, engine: fakeEngine().engine, env: {} });
  const none = await blocked.handler({}, { toolUseId: "t", chat: undefined });
  assert.equal(none.isError, true);
  const down = goalTools({ terminate: true, engine: async () => Promise.reject(new Error("Engine IPC disconnected")), env: { CYPHER_CHAT_ID: "c" } });
  const failed = await down[2].handler({ goal_id: "g", reason: "r" }, { toolUseId: "t", chat: undefined });
  assert.equal(failed.isError, true);
  assert.match(failed.content[0].text, /goal_wait failed: Engine IPC disconnected/);
});

test("the Pi adapter registers the three tools", async () => {
  const registered = [];
  const previous = process.env.CYPHER_CHAT_ID;
  process.env.CYPHER_CHAT_ID = "pi-chat";
  try {
    cypherGoal({ registerTool: (tool) => registered.push(tool) });
    assert.deepEqual(registered.map((t) => t.name), [...GOAL_TOOL_NAMES]);
    for (const [index, tool] of registered.entries()) {
      assert.equal(tool.description, fixture.tools[index].description);
      assert.equal(typeof tool.execute, "function");
    }
    // No engine in this process: the registered tool answers a tool error, never throws.
    const result = await registered[0].execute("call-1", { goal_id: "g", summary: "s" }, undefined, undefined, {});
    assert.equal(result.isError, true);
  } finally {
    if (previous === undefined) delete process.env.CYPHER_CHAT_ID;
    else process.env.CYPHER_CHAT_ID = previous;
  }
});

function fakeZ() {
  const chain = () => {
    const node = new Proxy(function () {}, { get: (_target, key) => (key === "then" ? undefined : () => node), apply: () => node });
    return node;
  };
  return new Proxy({}, { get: () => () => chain() });
}

test("the Claude adapter serves them as mcp__cypher__goal_* and says stop on an accepted call", async () => {
  const fake = fakeEngine();
  const handlers = new Map();
  const sdk = {
    z: fakeZ(),
    tool: (name, description, shape, handler) => {
      handlers.set(name, { description, shape, handler });
      return { name };
    },
    createSdkMcpServer: (options) => ({ type: "sdk", name: options.name, instance: options }),
  };
  const server = sdkServer(sdk, goalTools({ terminate: false, engine: fake.engine, env: { CYPHER_CHAT_ID: "cc-chat" } }), { chatFor: () => undefined });
  assert.deepEqual(server.names, ["mcp__cypher__goal_complete", "mcp__cypher__goal_blocked", "mcp__cypher__goal_wait"]);
  assert.deepEqual(Object.keys(handlers.get("goal_wait").shape).sort(), ["goal_id", "reason", "resume_after_ms"]);
  const reply = await handlers.get("goal_wait").handler({ goal_id: "g", reason: "CI" }, { _meta: { "claudecode/toolUseId": "tu-9" } });
  assert.equal(fake.calls[0].params.toolUseId, "tu-9");
  assert.equal(fake.calls[0].params.chatId, "cc-chat");
  assert.deepEqual(reply, { content: [{ type: "text", text: `goal_wait ok\n\n${STOP_NOTE}` }] });
});
