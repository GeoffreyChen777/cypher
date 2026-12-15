// The Claude driver's mapper against the shared wire: every `events[]` row of
// protocol/vectors/agent-events-v1.json (sdk messages → exactly the lines) and every
// `runtime: "claude"` row of tool-kinds-v1.json (docs/design/runtimes.md §2.1, §4).
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { isCompactRefusal, Mapper, NOTHING_TO_COMPACT } from "./mapper.ts";
import { claudeToolCall, piTypedCall } from "./tool-kinds.ts";

const here = dirname(fileURLToPath(import.meta.url));
const vectors = join(here, "..", "..", "protocol", "vectors");
const wire = JSON.parse(readFileSync(join(vectors, "agent-events-v1.json"), "utf8"));
const kinds = JSON.parse(readFileSync(join(vectors, "tool-kinds-v1.json"), "utf8"));
const notices = JSON.parse(readFileSync(join(vectors, "notice-text-v1.json"), "utf8"));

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
  // The message's own tokens (input + cache + its last delta's output), for a goal's budget (commands.md §3.1).
  assert.deepEqual(completed.event.usage, { totalTokens: 1017 });
  // A message whose start reported no usage carries none (never the previous message's).
  mapper.map({ type: "stream_event", event: { type: "message_start", message: { model: "claude-sonnet-5-5" } } });
  const [bare] = mapper.map({ type: "stream_event", event: { type: "message_stop" } });
  assert.equal(bare.event.usage, undefined);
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

test("the usage notice reads as on a Pi chat: the bridge's text, which both clients compact through notice-text-v1.json", () => {
  // Every compact row of the bridge's warning shape: the driver writes exactly its text, so the
  // phone and the desktop show exactly its `expect` ("Claude: 93% of weekly limit").
  const notices = JSON.parse(readFileSync(join(vectors, "notice-text-v1.json"), "utf8"));
  const rows = notices.compact.filter((row) => /^Claude rate limit warning: \d+% used \(\w*\)$/.test(row.text));
  assert.ok(rows.length >= 4);
  for (const row of rows) {
    const [, percent, window] = row.text.match(/(\d+)% used \((\w*)\)/);
    const mapper = new Mapper({ mint: () => "a" });
    const lines = mapper.map({ type: "rate_limit_event", rate_limit_info: { status: "allowed_warning", utilization: Number(percent) / 100, surpassedThreshold: 0.5, ...(window ? { rateLimitType: window } : {}) } });
    assert.deepEqual(lines.map((line) => line.event), [{ type: "notice", level: "warning", text: row.text }], row.name);
  }
  // The phase 2b live case.
  const mapper = new Mapper({ mint: () => "a" });
  const [line] = mapper.map({ type: "rate_limit_event", rate_limit_info: { status: "allowed_warning", rateLimitType: "seven_day", utilization: 0.93, surpassedThreshold: 0.75 } });
  assert.equal(line.event.text, "Claude rate limit warning: 93% used (seven_day)");
  assert.ok(notices.compact.some((row) => row.text === "Claude rate limit warning: 58% used (seven_day)" && row.expect === "Claude: 58% of weekly limit"));
});

test("usage warnings come as the bridge's do: again past a new 5% step or threshold, re-armed by allowed; a rejection once", () => {
  const mapper = new Mapper({ mint: () => "a" });
  const warn = (utilization, surpassedThreshold = 0.75) => mapper.map({ type: "rate_limit_event", rate_limit_info: { status: "allowed_warning", rateLimitType: "seven_day", utilization, surpassedThreshold } }).map((line) => line.event.text);
  assert.deepEqual(warn(0.93), ["Claude rate limit warning: 93% used (seven_day)"]);
  assert.deepEqual(warn(0.94), [], "same 5% step");
  assert.deepEqual(warn(0.95), ["Claude rate limit warning: 95% used (seven_day)"], "a new step");
  assert.deepEqual(warn(0.95, 0.9), ["Claude rate limit warning: 95% used (seven_day)"], "a new threshold");
  assert.deepEqual(mapper.map({ type: "rate_limit_event", rate_limit_info: { status: "allowed" } }), []);
  assert.deepEqual(warn(0.95, 0.9), ["Claude rate limit warning: 95% used (seven_day)"], "re-armed by the window's reset");
  const rejected = { type: "rate_limit_event", rate_limit_info: { status: "rejected", rateLimitType: "five_hour" } };
  assert.deepEqual(mapper.map(rejected).map((line) => line.event), [{ type: "notice", level: "warning", text: "Claude subscription rate limit reached (five_hour) — resets at unknown" }]);
  assert.deepEqual(mapper.map(rejected), [], "once per rejection");
  const overage = mapper.map({ type: "rate_limit_event", rate_limit_info: { status: "rejected", rateLimitType: "seven_day", isUsingOverage: true } });
  assert.equal(overage[0].event.text, "Claude subscription rate limit reached (seven_day) — requests are now billed to Extra Usage");
});

test("agent-events-v1: TodoWrite's tool_result resolves the live plan row (no output, never its own row); subagent frames are not the main thread's", () => {
  const row = wire.events.find((item) => item.name.startsWith("ToolCall: TodoWrite"));
  const mapper = new Mapper({ mint: () => "a" });
  mapper.map(row.sdk[0]);
  // Before the fix nothing resolved acp-plan: the plan row span after the turn had ended.
  assert.deepEqual(mapper.map({ type: "user", message: { content: [{ type: "tool_result", tool_use_id: "toolu_01Todo000000000000000000", content: "ok" }] } }), [
    { type: "event", event: { type: "toolResult", id: "acp-plan", isError: false } },
  ]);
  // A failed update marks it failed; the next good one resolves it again.
  mapper.map(row.sdk[2]);
  const failed = mapper.map(row.sdk[3]);
  assert.deepEqual(failed.map((line) => line.event), [{ type: "toolResult", id: "acp-plan", isError: true }]);
  mapper.map({ ...row.sdk[2], message: { ...row.sdk[2].message, content: [{ ...row.sdk[2].message.content[0], id: "toolu_again" }] } });
  assert.deepEqual(mapper.map({ type: "user", message: { content: [{ type: "tool_result", tool_use_id: "toolu_again", content: "ok" }] } }).map((line) => line.event), [
    { type: "toolResult", id: "acp-plan", isError: false },
  ]);
  // Another tool's result in the same message is its own row.
  mapper.map({ type: "assistant", message: { id: "m", content: [{ type: "tool_use", id: "toolu_r", name: "Read", input: { file_path: "/a" } }] }, parent_tool_use_id: null });
  assert.deepEqual(mapper.map({ type: "user", message: { content: [{ type: "tool_result", tool_use_id: "toolu_r", content: "x" }] } }).map((line) => line.event.id), ["toolu_r"]);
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

test("notice-text-v1 compactRefusal: nothing to compact is told apart from a failed compaction, as the Pi harness does", () => {
  assert.equal(NOTHING_TO_COMPACT, notices.nothingToCompact);
  assert.ok(notices.compactRefusal.length >= 8);
  for (const row of notices.compactRefusal) assert.equal(isCompactRefusal(row.text), row.refusal, row.name);
});

test("system subtypes (permission-runtime-gaps item 10): every subtype of the SDK is in the table; a refusal's fallback model is recorded as the one answering", async () => {
  const { SYSTEM_SUBTYPES } = await import("./mapper.ts");
  // Every `system` subtype the SDK declares has a row (or is read by `system()` itself): SDK 0.3.346's, as recorded,
  // and the installed SDK's when there is one (CI's runtime lane has no install).
  const recorded = ["api_retry", "background_tasks_changed", "commands_changed", "compact_boundary", "control_request_progress", "elicitation_complete", "files_persisted", "hook_progress", "hook_response", "hook_started", "informational", "init", "local_command_output", "memory_recall", "mirror_error", "model_refusal_fallback", "model_refusal_no_fallback", "notification", "permission_denied", "plugin_install", "session_state_changed", "session_writes_lost", "status", "task_notification", "task_progress", "task_started", "task_updated", "thinking_tokens", "worker_shutting_down"];
  const installed = join(here, "..", "node_modules", "@anthropic-ai", "claude-agent-sdk", "sdk.d.ts");
  const declared = existsSync(installed) ? [...readFileSync(installed, "utf8").matchAll(/type: 'system';\s*subtype: '([a-z_]+)';/g)].map((match) => match[1]) : [];
  for (const subtype of [...recorded, ...declared]) assert.ok(subtype === "init" || subtype === "compact_boundary" || SYSTEM_SUBTYPES[subtype], `system/${subtype} has no row`);
  for (const [subtype, row] of Object.entries(SYSTEM_SUBTYPES)) assert.ok("notice" in row || row.quiet.length > 8, `${subtype}: a quiet row says why`);
  // The fallback model answers for the session from then on: a message without a model of its own names it.
  const mapper = new Mapper({ mint: () => "m-1" });
  mapper.map({ type: "system", subtype: "init", model: "claude-opus-5-5", session_id: "s", tools: [], slash_commands: [] });
  mapper.map({ type: "system", subtype: "model_refusal_fallback", scope: "session", original_model: "claude-opus-5-5", fallback_model: "claude-sonnet-5-5", content: "" });
  mapper.map({ type: "stream_event", event: { type: "message_start", message: {} } });
  const done = mapper.map({ type: "stream_event", event: { type: "message_stop" } });
  assert.deepEqual(done[0].event.model, { model: "claude-sonnet-5-5", requested: "claude-opus-5-5" });
  // A side task's fallback (`scope: "local"`) leaves the session's model as it was.
  const local = new Mapper({ mint: () => "m-2" });
  local.map({ type: "system", subtype: "init", model: "claude-opus-5-5", session_id: "s", tools: [], slash_commands: [] });
  const said = local.map({ type: "system", subtype: "model_refusal_fallback", scope: "local", original_model: "claude-opus-5-5", fallback_model: "claude-haiku-5-5", content: "" });
  assert.match(said[0].event.text, /^A side task came from claude-haiku-5-5/);
  assert.equal(local.answeringModel, undefined);
});
