// The workspace tools as Pi runs them: a refused call is an error result
// with the engine's words, and propose_plan's schema carries the engine's
// caps. Needs no install: `typebox` is a stand-in that builds the same JSON
// Schema shapes, and the engine is a stub module.
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

const TYPEBOX = `
const OPTIONAL = Symbol.for("bot-tools.test.optional");
const required = (properties) => Object.keys(properties).filter((key) => !properties[key][OPTIONAL]);
export const Type = {
  Object: (properties, options = {}) => ({ type: "object", properties, required: required(properties), ...options }),
  Optional: (schema) => ({ ...schema, [OPTIONAL]: true }),
  String: (options = {}) => ({ type: "string", ...options }),
  Number: (options = {}) => ({ type: "number", ...options }),
  Integer: (options = {}) => ({ type: "integer", ...options }),
  Boolean: (options = {}) => ({ type: "boolean", ...options }),
  Literal: (value) => ({ const: value }),
  Union: (anyOf, options = {}) => ({ anyOf, ...options }),
  Array: (items, options = {}) => ({ type: "array", items, ...options }),
};
`;
registerHooks({
  resolve(specifier, context, next) {
    if (specifier === "typebox") {
      return { url: `data:text/javascript,${encodeURIComponent(TYPEBOX)}`, shortCircuit: true };
    }
    return next(specifier, context);
  },
});

// The engine: each test sets what `BotTool` answers.
const dir = mkdtempSync(join(tmpdir(), "cypher-bot-tools-"));
const client = join(dir, "engine-client.mjs");
writeFileSync(
  client,
  "export async function connectEngine() { return { call: (...args) => globalThis.botToolsEngine(...args) }; }\n",
);
process.env.CYPHER_ENGINE_CLIENT_MODULE = client;
process.env.CYPHER_BOT_ID = "bot-1";
process.env.CYPHER_CHAT_ID = "bot-chat";

const { default: extension, PLAN_LIMITS, BOT_TOOL_DESCRIPTORS } = await import("./bot-tools.ts");
const tools = new Map();
const handlers = new Map();
extension({
  on: (event, handler) => handlers.set(event, handler),
  appendEntry() {},
  registerTool: (tool) => tools.set(tool.name, tool),
});

const plan = { title: "Fix rounding", steps: [{ title: "Fix it", detail: "x".repeat(1_600) }] };
const REFUSAL = "Step 1's detail has 1600 characters; a step's detail holds at most 1500.";

test("a refusal is an error result with the engine's words", async () => {
  const calls = [];
  // The engine answers a refusal (rpc/bots.rs `bot_tool`), flagged.
  globalThis.botToolsEngine = async (method, params) => {
    calls.push({ method, params });
    return { text: REFUSAL, isError: true };
  };
  const result = await tools.get("propose_plan").execute("call-1", plan);
  assert.equal(result.isError, true);
  assert.deepEqual(result.content, [{ type: "text", text: REFUSAL }]);
  assert.deepEqual(calls, [
    { method: "BotTool", params: { chatId: "bot-chat", tool: "propose_plan", args: plan, toolCallId: "call-1" } },
  ]);
  // Every workspace tool is answered the same way.
  const finished = await tools.get("finish_work").execute("call-2", { outcome: "done", result: "r" });
  assert.equal(finished.isError, true);
  assert.equal(finished.content[0].text, REFUSAL);
});

test("a call that fails on the way is an error result naming the tool", async () => {
  globalThis.botToolsEngine = async () => {
    throw new Error("Engine IPC request timed out");
  };
  const result = await tools.get("propose_plan").execute("call-3", plan);
  assert.equal(result.isError, true);
  assert.deepEqual(result.content, [{ type: "text", text: "Propose a plan failed: Engine IPC request timed out" }]);
});

test("an answer is an ordinary result", async () => {
  const made = "The plan \"Fix rounding\" (work w1) is waiting for your owner's approval.";
  globalThis.botToolsEngine = async () => ({ text: made });
  const result = await tools.get("propose_plan").execute("call-4", plan);
  assert.equal(result.isError, undefined);
  assert.deepEqual(result.content, [{ type: "text", text: made }]);
});

test("the direct-tool gate lets a call through only on allow", async () => {
  const gate = handlers.get("tool_call");
  globalThis.botToolsEngine = async () => ({ text: "allow" });
  assert.equal(await gate({ toolName: "bash", input: { command: "ls" } }), undefined);
  assert.equal(await gate({ toolName: "memory", input: {} }), undefined, "not one of Pi's own tools");
  globalThis.botToolsEngine = async () => ({ text: "Work directly is off.", isError: true });
  assert.deepEqual(await gate({ toolName: "bash", input: { command: "ls" } }), { block: true, reason: "Work directly is off." });
  assert.deepEqual(await gate({ toolName: "wait", input: { label: "CI", command: "gh pr checks 1" } }), { block: true, reason: "Work directly is off." });
  let seenArgs;
  globalThis.botToolsEngine = async (_method, params) => {
    seenArgs = params.args;
    return { text: "allow" };
  };
  assert.equal(await gate({ toolName: "wait", input: { label: "job", pid: 42, log_path: "/tmp/job.log" } }), undefined);
  assert.deepEqual(seenArgs, { tool: "wait", command: undefined, path: "/tmp/job.log" });
  globalThis.botToolsEngine = async () => ({ text: "allow", isError: true });
  assert.equal((await gate({ toolName: "bash", input: { command: "ls" } })).block, true, "a flagged answer never allows");
  // Backward-compatible non-blocking routing hint: `allow` with side-band `hint`
  // never blocks even when `pi.sendMessage` is absent.
  globalThis.botToolsEngine = async () => ({ text: "allow", hint: "[Cypher routing hint: delegate]" });
  assert.equal(await gate({ toolName: "edit", input: { path: "/repo/f6.rs" } }), undefined);
});

test("the direct-tool gate delivers optional non-blocking routing hints via hidden steer without blocking", async () => {
  const sent = [];
  const localHandlers = new Map();
  extension({
    on: (event, handler) => localHandlers.set(event, handler),
    appendEntry() {},
    registerTool() {},
    sendMessage: (message, options) => sent.push({ message, options }),
  });
  const gate = localHandlers.get("tool_call");
  globalThis.botToolsEngine = async () => ({ text: "allow" });
  assert.equal(await gate({ toolName: "edit", input: { path: "/repo/a.rs" } }), undefined);
  assert.deepEqual(sent, []);

  const hint = "[Cypher routing hint: this turn has edited 6 distinct files directly.]";
  globalThis.botToolsEngine = async () => ({ text: "allow", hint });
  assert.equal(await gate({ toolName: "edit", input: { path: "/repo/f6.rs" } }), undefined);
  assert.deepEqual(sent, [
    {
      message: { customType: "cypher-work-hint", content: hint, display: false },
      options: { triggerTurn: false, deliverAs: "steer" },
    },
  ]);

  // Refusals never send a hint and still block.
  globalThis.botToolsEngine = async () => ({ text: "Work directly is off.", isError: true, hint });
  assert.deepEqual(await gate({ toolName: "edit", input: { path: "/repo/f7.rs" } }), {
    block: true,
    reason: "Work directly is off.",
  });
  assert.equal(sent.length, 1);
});

test("propose_plan's schema carries the engine's caps", () => {
  const schema = tools.get("propose_plan").parameters;
  const step = schema.properties.steps.items;
  assert.equal(schema.properties.title.maxLength, PLAN_LIMITS.TITLE_MAX);
  assert.equal(schema.properties.summary.maxLength, PLAN_LIMITS.DETAIL_MAX);
  assert.equal(step.properties.title.maxLength, PLAN_LIMITS.STEP_TITLE_MAX);
  assert.equal(step.properties.detail.maxLength, PLAN_LIMITS.PLAN_BODY_MAX);
  assert.equal(schema.properties.steps.maxItems, PLAN_LIMITS.PLAN_STEPS_MAX);
  const limit = schema.properties.time_limit_minutes;
  assert.deepEqual(
    [limit.minimum, limit.maximum],
    [PLAN_LIMITS.PLAN_TIME_LIMIT_MIN_MINUTES, PLAN_LIMITS.PLAN_TIME_LIMIT_MAX_MINUTES],
  );
  // The descriptions say the same numbers.
  assert.match(schema.properties.title.description, /at most 120 characters/);
  assert.match(step.properties.detail.description, /at most 30,000 characters across the plan$/);
  const result = tools.get("finish_work").parameters.properties.result;
  assert.equal(result.maxLength, PLAN_LIMITS.RESULT_BODY_MAX);
  assert.match(result.description, /^Concise: .*at most 30,000 characters$/);
  assert.match(limit.description, /15 to 4320 \(72 hours\)/);
  // A level is one of the three the engine knows, and its quote has the engine's cap.
  assert.deepEqual(
    schema.properties.level.anyOf.map((option) => option.const),
    ["read-only", "workspace-write", "danger-full-access"],
  );
  assert.equal(schema.properties.level_quote.maxLength, PLAN_LIMITS.LEVEL_QUOTE_MAX);
  assert.match(tools.get("propose_plan").description, /delegate_work/);
  assert.match(tools.get("propose_plan").description, /bounded context brief anchored to this topic/);
});

test("delegate_work is model-only, carries the engine's caps, and forwards through BotTool", async () => {
  const registered = tools.get("delegate_work");
  assert.ok(registered, "delegate_work is registered");
  assert.equal(registered.label, "Delegated work");
  assert.equal(registered.exposure, "model-only");
  const descriptor = BOT_TOOL_DESCRIPTORS.find((tool) => tool.name === "delegate_work");
  assert.ok(descriptor && !descriptor.readOnly, "delegate_work mutates state");

  const schema = registered.parameters;
  assert.deepEqual(schema.required, ["title", "project", "prompt"]);
  assert.deepEqual(Object.keys(schema.properties), [
    "title",
    "project",
    "prompt",
    "summary",
    "worktree",
    "session",
    "time_limit_minutes",
  ]);
  assert.equal(schema.properties.title.maxLength, PLAN_LIMITS.TITLE_MAX);
  assert.equal(schema.properties.prompt.maxLength, PLAN_LIMITS.PLAN_BODY_MAX);
  assert.equal(schema.properties.summary.maxLength, PLAN_LIMITS.DETAIL_MAX);
  assert.equal(schema.properties.worktree.type, "boolean");
  assert.deepEqual(Object.keys(schema.properties.session.properties), ["model", "thinking", "fast"]);
  assert.deepEqual(
    [schema.properties.time_limit_minutes.minimum, schema.properties.time_limit_minutes.maximum],
    [PLAN_LIMITS.PLAN_TIME_LIMIT_MIN_MINUTES, PLAN_LIMITS.PLAN_TIME_LIMIT_MAX_MINUTES],
  );

  const calls = [];
  const args = { title: "Fix auth tests", project: "billing", prompt: "Fix failing tests", worktree: true };
  globalThis.botToolsEngine = async (method, params) => {
    calls.push({ method, params });
    return { text: 'Delegated work "Fix auth tests" (work w2) started.' };
  };
  const ok = await registered.execute("call-del-1", args);
  assert.equal(ok.isError, undefined);
  assert.deepEqual(calls, [
    { method: "BotTool", params: { chatId: "bot-chat", tool: "delegate_work", args, toolCallId: "call-del-1" } },
  ]);

  globalThis.botToolsEngine = async () => ({ text: "Permission elevation requires propose_plan.", isError: true });
  const refused = await registered.execute("call-del-2", args);
  assert.equal(refused.isError, true);
  assert.equal(refused.content[0].text, "Permission elevation requires propose_plan.");
});

test("a routine's prompt and a shortcut's request carry their cap", () => {
  const saveRoutine = tools.get("save_routine").parameters;
  const prompt = saveRoutine.properties.prompt;
  const request = tools.get("save_shortcut").parameters.properties.request;
  for (const field of [prompt, request]) {
    assert.equal(field.maxLength, PLAN_LIMITS.PROMPT_MAX);
    assert.match(field.description, /at most 4,000 characters$/);
  }
  // Routine scope fields match SaveRoutineParams (parallel topics).
  assert.deepEqual(
    saveRoutine.properties.scope.anyOf.map((option) => option.const),
    ["topic", "workspace"],
  );
  assert.equal(saveRoutine.properties.topic_chat_id.type, "string");
  assert.ok(!saveRoutine.required.includes("scope"));
  assert.ok(!saveRoutine.required.includes("topic_chat_id"));
});

test("the tools are descriptors in the shared module's shape, registered through the Pi adapter", async () => {
  // pi-runtime/tools/tool.ts `CypherTool` (docs/design/runtimes.md §6.1): name, label, description, schema, handler.
  assert.deepEqual(BOT_TOOL_DESCRIPTORS.map((tool) => tool.name), [...tools.keys()]);
  for (const descriptor of BOT_TOOL_DESCRIPTORS) {
    for (const key of ["name", "label", "description"]) assert.equal(typeof descriptor[key], "string", `${descriptor.name}.${key}`);
    assert.equal(typeof descriptor.parameters, "object", descriptor.name);
    assert.equal(typeof descriptor.handler, "function", descriptor.name);
    // What Pi receives is the descriptor without the shared module's own fields.
    const registered = tools.get(descriptor.name);
    assert.ok(!("handler" in registered) && !("readOnly" in registered), descriptor.name);
    assert.equal(registered.parameters, descriptor.parameters, descriptor.name);
  }
  // Read-only ones may run beside other calls (the SDK adapter's readOnlyHint); nothing that changes state is.
  const readOnly = BOT_TOOL_DESCRIPTORS.filter((tool) => tool.readOnly).map((tool) => tool.name);
  assert.ok(readOnly.includes("read_session") && readOnly.includes("wait_for_session"));
  for (const name of readOnly) assert.match(name, /^(list_|get_|read_|search_|session_activity|project_git|wait_for_session)/);
  // The handler is the same call execute makes.
  const calls = [];
  globalThis.botToolsEngine = async (method, params) => {
    calls.push({ method, params });
    return { text: "ok" };
  };
  const listed = BOT_TOOL_DESCRIPTORS.find((tool) => tool.name === "list_work");
  assert.deepEqual((await listed.handler({}, { toolUseId: "call-9" })).content, [{ type: "text", text: "ok" }]);
  assert.deepEqual(calls, [{ method: "BotTool", params: { chatId: "bot-chat", tool: "list_work", args: {}, toolCallId: "call-9" } }]);
});

test("the decision and topic tools carry the engine's caps", async () => {
  const record = tools.get("record_decision").parameters;
  assert.deepEqual(record.required, ["decision", "quote"]);
  assert.equal(record.properties.decision.maxLength, PLAN_LIMITS.DECISION_TEXT_MAX);
  assert.equal(record.properties.quote.maxLength, PLAN_LIMITS.DECISION_WORDS_MAX);
  assert.match(record.properties.quote.description, /at most 200 characters$/);
  assert.equal(record.properties.supersedes.type, "array");
  const list = tools.get("list_decisions");
  assert.deepEqual(list.parameters.required, []);
  assert.ok(BOT_TOOL_DESCRIPTORS.find((tool) => tool.name === "list_decisions").readOnly);
  assert.ok(!BOT_TOOL_DESCRIPTORS.find((tool) => tool.name === "record_decision").readOnly);
  const finish = tools.get("finish_topic").parameters;
  assert.deepEqual(finish.required, ["title", "summary"]);
  assert.equal(finish.properties.title.maxLength, PLAN_LIMITS.TOPIC_TITLE_MAX);
  assert.equal(finish.properties.summary.maxLength, PLAN_LIMITS.TOPIC_SUMMARY_MAX);
  // A refused quote comes back as an error result with the engine's words.
  const refusal = "That isn't something your owner wrote in this topic.";
  globalThis.botToolsEngine = async () => ({ text: refusal, isError: true });
  const result = await tools.get("record_decision").execute("call-d", { decision: "Ship it", quote: "ship" });
  assert.equal(result.isError, true);
  assert.equal(result.content[0].text, refusal);
});
