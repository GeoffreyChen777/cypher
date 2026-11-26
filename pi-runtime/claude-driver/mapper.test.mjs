// The Claude driver's mapper against the shared wire: every `events[]` row of
// protocol/vectors/agent-events-v1.json (sdk messages → exactly the lines) and every
// `runtime: "claude"` row of tool-kinds-v1.json (docs/design/runtimes.md §2.1, §4).
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { Mapper } from "./mapper.ts";
import { claudeToolCall, piTypedCall } from "./tool-kinds.ts";

const here = dirname(fileURLToPath(import.meta.url));
const vectors = join(here, "..", "..", "protocol", "vectors");
const wire = JSON.parse(readFileSync(join(vectors, "agent-events-v1.json"), "utf8"));
const kinds = JSON.parse(readFileSync(join(vectors, "tool-kinds-v1.json"), "utf8"));

/** The ids a row's lines name, in order: the mapper mints exactly these (then fresh ones). */
function mintFor(lines) {
  const ids = [];
  for (const { event } of lines) for (const key of ["assistantMessageId", "nextAssistantMessageId"]) if (event[key] && !ids.includes(event[key])) ids.push(event[key]);
  let fresh = 0;
  return () => ids.shift() ?? `fresh-${++fresh}`;
}

test("agent-events-v1: every events[] row maps to exactly its lines", () => {
  assert.ok(wire.events.length >= 18);
  for (const row of wire.events) {
    // ToolResult.permission comes from the policy's record; the row's own expectation stands in for it.
    const records = new Map(row.lines.filter(({ event }) => event.type === "toolResult" && event.permission && !event.isError).map(({ event }) => [event.id, event.permission]));
    const mapper = new Mapper({ mint: mintFor(row.lines), servers: ["github"], permissionOf: (id) => records.get(id) });
    if (row.name.startsWith("Done {interrupted}")) mapper.interrupting = true;
    // A result names its turn's model as init reported it.
    if (row.sdk.some((message) => message.type === "result" || message.type === "stream_event")) mapper.initModel = "claude-haiku-5-5";
    const lines = row.sdk.flatMap((message) => mapper.map(message));
    if (row.side) lines.push(mapper.progress(row.side.toolUseId, row.side.output));
    assert.deepEqual(lines, row.lines, row.name);
  }
});

test("agent-events-v1: later inits emit nothing; AvailableCommands only when the list changed", () => {
  const init = wire.events[0].sdk[0];
  const mapper = new Mapper({ mint: () => "id-1" });
  assert.equal(mapper.map(init).length, 2);
  assert.deepEqual(mapper.map(init), []);
  const changed = mapper.map({ ...init, slash_commands: ["compact"] });
  assert.deepEqual(changed.map((line) => line.event.type), ["availableCommands"]);
});

test("agent-events-v1: a stray tool in the first init fails the start (Error + Done errored)", () => {
  const init = { ...wire.events[0].sdk[0], tools: ["Read", "mcp__claude_ai_Gmail__search"] };
  const mapper = new Mapper({ mint: () => "id-1", allowedTool: (name) => name === "Read" });
  const lines = mapper.map(init);
  assert.deepEqual(lines.map((line) => line.event.type), ["error", "done"]);
  assert.equal(lines[1].event.status, "errored");
  assert.match(lines[0].event.message, /mcp__claude_ai_Gmail__search/);
});

test("agent-events-v1: the first send's started is no steer; each steer uuid is Steered once; a folded uuid never started gets its Steered before Done", () => {
  let n = 0;
  const mapper = new Mapper({ mint: () => `m${++n}` });
  for (const uuid of ["first", "steer", "late"]) mapper.noteSend(uuid);
  assert.deepEqual(mapper.map({ type: "command_lifecycle", command_uuid: "first", state: "started" }), []);
  const steered = mapper.map({ type: "command_lifecycle", command_uuid: "steer", state: "started" });
  assert.deepEqual(steered, [{ type: "event", event: { type: "steered", assistantMessageId: "m1", nextAssistantMessageId: "m2" } }]);
  assert.deepEqual(mapper.map({ type: "command_lifecycle", command_uuid: "steer", state: "started" }), []);
  const done = mapper.map({ type: "result", subtype: "success", is_error: false, result: "ok", session_id: "s", user_message_uuids: ["first", "steer", "late"] });
  assert.deepEqual(done.map((line) => line.event.type), ["steered", "done"]);
  assert.deepEqual(done[0].event, { type: "steered", assistantMessageId: "m2", nextAssistantMessageId: "m3" });
});

test("agent-events-v1: ContextUsage is the turn's last API call; requested only when the answering model differs from init's", () => {
  const mapper = new Mapper({ mint: () => "a" });
  mapper.map({ type: "system", subtype: "init", model: "claude-opus-5-5", session_id: "s", tools: [], slash_commands: [] });
  mapper.map({ type: "stream_event", event: { type: "message_start", message: { model: "claude-sonnet-5-5", usage: { input_tokens: 10, cache_read_input_tokens: 1000, output_tokens: 1 } } } });
  mapper.map({ type: "stream_event", event: { type: "message_delta", usage: { output_tokens: 7 } } });
  const [completed] = mapper.map({ type: "stream_event", event: { type: "message_stop" } });
  assert.deepEqual(completed.event.model, { model: "claude-sonnet-5-5", requested: "claude-opus-5-5" });
  const lines = mapper.map({ type: "result", subtype: "success", result: "x", session_id: "s", usage: { input_tokens: 50, output_tokens: 20, cache_read_input_tokens: 2000 }, modelUsage: { "claude-opus-5-5": { contextWindow: 200000 } } });
  assert.deepEqual(lines[0].event, { type: "usage", inputTokens: 2050, outputTokens: 20 });
  assert.deepEqual(lines[1].event, { type: "contextUsage", used: 1017, size: 200000 });
});

test("agent-events-v1: a rate-limit warning is one Notice per window and threshold; allowed is dropped", () => {
  const row = wire.events.find((item) => item.name.startsWith("Notice: rate-limit"));
  const mapper = new Mapper({ mint: () => "a" });
  assert.equal(mapper.map(row.sdk[0]).length, 1);
  assert.equal(mapper.map(row.sdk[0]).length, 0);
  assert.equal(mapper.map({ type: "rate_limit_event", rate_limit_info: { status: "allowed" } }).length, 0);
});

test("agent-events-v1: TodoWrite's tool_result is dropped; subagent frames are not the main thread's", () => {
  const row = wire.events.find((item) => item.name.startsWith("ToolCall: TodoWrite"));
  const mapper = new Mapper({ mint: () => "a" });
  mapper.map(row.sdk[0]);
  assert.deepEqual(mapper.map({ type: "user", message: { content: [{ type: "tool_result", tool_use_id: "toolu_01Todo000000000000000000", content: "ok" }] } }), []);
  assert.deepEqual(mapper.map({ ...wire.events[1].sdk[0], parent_tool_use_id: "toolu_x" }), []);
});

test("tool-kinds-v1: every claude row decodes as the vector says (and every pi row through the stripped path)", () => {
  const rows = kinds.cases ?? kinds.rows ?? kinds.vectors;
  const claude = rows.filter((row) => row.runtime === "claude");
  assert.ok(claude.length >= 27, `${claude.length} claude rows`);
  for (const row of claude) {
    const { id, call } = claudeToolCall("toolu_x", row.tool, row.input, row.mcpServers ?? []);
    assert.deepEqual(call, row.expect, row.name);
    assert.equal(id, row.toolCallId ?? "toolu_x", row.name);
  }
  for (const row of rows.filter((item) => item.runtime === "pi")) assert.deepEqual(piTypedCall(row.tool, row.input, row.mcpServers ?? []), row.expect, row.name);
});
