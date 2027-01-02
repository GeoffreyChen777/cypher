// The agy driver's mapper and tool kinds against the recorded frames of
// protocol/vectors/agy-acp-v1.json (`updates`, `turns`, `toolKinds`) and the `runtime: "agy"`
// rows of protocol/vectors/tool-kinds-v1.json (docs/design/antigravity.md §3).
//
//   node --test pi-runtime/agy-driver/mapper.test.mjs
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { AgyMapper, commandOutput, withoutCodemodeHeader } from "./mapper.ts";
import { AGY_PLAN_TOOLS, agyToolCall, agyToolRow } from "./tool-kinds.ts";
import { AGY_POLICY_TOOLS } from "./policy-host.ts";
import { LIVE_PLAN_TOOL_ID, piTypedCall } from "../claude-driver/tool-kinds.ts";

const here = dirname(fileURLToPath(import.meta.url));
const vectors = join(here, "..", "..", "protocol", "vectors");
const agy = JSON.parse(readFileSync(join(vectors, "agy-acp-v1.json"), "utf8"));
const kinds = JSON.parse(readFileSync(join(vectors, "tool-kinds-v1.json"), "utf8"));
const steps = JSON.parse(readFileSync(join(vectors, "agy-update-steps-v1.json"), "utf8"));

/** A vector value: `<…>` placeholders match any string (or null), everything else exactly. */
export function matches(got, want, path = "$") {
  if (typeof want === "string" && /^<.*>$/.test(want)) {
    assert.ok(got === null || typeof got === "string", `${path}: a string for ${want}, got ${JSON.stringify(got)}`);
    return;
  }
  if (Array.isArray(want)) {
    assert.ok(Array.isArray(got), `${path}: an array`);
    assert.equal(got.length, want.length, `${path}: ${JSON.stringify(got)} vs ${JSON.stringify(want)}`);
    want.forEach((item, index) => matches(got[index], item, `${path}[${index}]`));
    return;
  }
  if (want && typeof want === "object") {
    assert.ok(got && typeof got === "object", `${path}: an object, got ${JSON.stringify(got)}`);
    assert.deepEqual(Object.keys(got).sort(), Object.keys(want).sort(), `${path}: keys of ${JSON.stringify(got)}`);
    for (const key of Object.keys(want)) matches(got[key], want[key], `${path}.${key}`);
    return;
  }
  assert.deepEqual(got, want, path);
}

/** The hook records the vector's cases imply: what the policy decided for each call id. */
const RECORDS = {
  call_6282865647726381831: { outcome: "allowed", scope: "once" },
  call_17997621037895345213: { outcome: "allowed", scope: "rule" },
  call_5250001047127298685: { outcome: "allowed", scope: "rule" },
  call_2625119526102625322: { outcome: "allowed", scope: "rule" },
  call_2826832268395832013: { outcome: "denied", scope: "rule" },
};

function mapper(servers = ["cypher-probe", "github"]) {
  let n = 0;
  return new AgyMapper({ mint: () => `msg-${++n}`, servers, permissionOf: (id) => RECORDS[id] });
}

/** Replays a case's `acp` frames through the mapper as the driver feeds them. */
export function replay(m, acp) {
  const lines = [];
  // A reply whose prompt the case does not list was sent before it (the first prompt of a steer, a plain turn).
  const prompted = new Set(acp.filter((frame) => frame.method === "session/prompt").map((frame) => frame.id));
  for (const frame of acp) if (frame.result && !frame.method && !prompted.has(frame.id)) m.prompt(frame.id);
  for (const frame of acp) {
    if (frame.method === "session/prompt") {
      const text = frame.params.prompt.map((part) => part.text ?? "").join("");
      m.prompt(frame.id, { compact: /^\/compact(\s|$)/.test(text) });
    } else if (frame.method === "session/update") lines.push(...m.update(frame.params.update));
    else if (frame.method) continue; // session/cancel and other outgoing requests carry no lines
    else if (frame.result) lines.push(...m.reply(frame.id, frame.result));
  }
  return lines;
}

for (const item of agy.updates) {
  test(`agy updates: ${item.name}`, () => {
    const m = mapper();
    // A call's result follows its row: replay the matching tool_call first when the case starts at the update.
    for (const frame of item.acp) {
      const update = frame.params.update;
      if (update.sessionUpdate === "tool_call_update") m.update({ ...update, sessionUpdate: "tool_call", status: "in_progress" });
    }
    matches(replay(m, item.acp), item.lines);
  });
}

for (const item of agy.turns) {
  test(`agy turns: ${item.name}`, () => {
    const m = mapper();
    m.started({ sessionId: item.acp.find((frame) => frame.params?.sessionId)?.params.sessionId ?? "a9e1c2d3-0001-4000-8000-000000000001", model: "gemini-4-hydrogen", cwd: "/w" });
    const lines = replay(m, item.acp);
    matches(lines, item.lines);
  });
}

test("agy turns: the steer's text is the whole turn's and the next message id is minted", () => {
  const m = mapper();
  m.started({ sessionId: "s", model: "m", cwd: "/w" });
  assert.equal(m.prompt(1), false);
  m.update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "one " } });
  assert.equal(m.prompt(2), true);
  // The interrupted prompt's early end_turn is not the boundary (N1): agy's model call streams on.
  assert.deepEqual(m.reply(1, { stopReason: "end_turn" }), []);
  m.update({ sessionUpdate: "usage_update", used: 10, size: 100 });
  const first = m.update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "two" } });
  assert.equal(first[0].event.type, "steered");
  assert.equal(first[0].event.assistantMessageId, "msg-1");
  assert.equal(first[0].event.nextAssistantMessageId, "msg-2");
  const last = m.reply(2, { stopReason: "end_turn" });
  assert.equal(last.at(-1).event.result, "one \n\ntwo", "the whole turn's, each answer its own paragraph (A10)");
  assert.equal(m.turnOpen, false);
});

/** What a list of lines shows in order: text, steered, usage/context, tool rows. */
const shape = (lines) =>
  lines.map((line) => {
    const body = line.event;
    if (body.type === "textDelta") return `text:${body.text}`;
    if (body.type === "toolCall") return `call:${body.id}`;
    if (body.type === "toolResult") return `result:${body.id}`;
    return body.type;
  });

// N1 (antigravity-report.md): agy answers the interrupted prompt's session/prompt with end_turn at once
// (11 ms after the steer, out1 turn 6) while the model call in progress streams on; agy reads the
// queued steer at its NEXT model call. A model call is [thought][message] then usage_update, then its
// tool calls (out1). So the boundary is the first output of the first model call after the steer.
test("N1 steer boundary: a steer mid-stream splits at agy's next model call, not where the steer arrived", () => {
  const m = mapper();
  m.started({ sessionId: "s", model: "m", cwd: "/w" });
  const out = [];
  m.prompt(1);
  out.push(...m.update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "40. There" } }));
  m.prompt(2);
  out.push(...m.reply(1, { stopReason: "end_turn" }));
  out.push(...m.update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: " are around 300 species." } }));
  out.push(...m.update({ sessionUpdate: "usage_update", used: 13000, size: 1048576 }));
  out.push(...m.update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Squid: 3." } }));
  out.push(...m.update({ sessionUpdate: "usage_update", used: 13300, size: 1048576 }));
  out.push(...m.reply(2, { stopReason: "end_turn" }));
  assert.deepEqual(shape(out).filter((item) => item !== "usage"), ["text:40. There", "text: are around 300 species.", "contextUsage", "steered", "text:Squid: 3.", "contextUsage", "done"]);
  assert.equal(out.at(-1).event.result, "40. There are around 300 species.\n\nSquid: 3.", "each answer its own paragraph");
});

test("N1 steer boundary: a steer while a tool runs splits before the next model call's text; the tool stays in the first answer", () => {
  const m = mapper();
  m.started({ sessionId: "s", model: "m", cwd: "/w" });
  const out = [];
  m.prompt(1);
  out.push(...m.update({ sessionUpdate: "usage_update", used: 13015, size: 1048576 }));
  out.push(...m.update({ sessionUpdate: "tool_call", toolCallId: "c1", name: "run_command", args: { CommandLine: "sleep 8" }, status: "in_progress" }));
  m.prompt(2);
  out.push(...m.reply(1, { stopReason: "end_turn" }));
  out.push(...m.update({ sessionUpdate: "tool_call_update", toolCallId: "c1", name: "run_command", status: "completed", rawOutput: { output: "first-done", exit_code: 0 } }));
  out.push(...m.update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "7 * 6 = 42" } }));
  out.push(...m.update({ sessionUpdate: "usage_update", used: 13297, size: 1048576 }));
  out.push(...m.reply(2, { stopReason: "end_turn" }));
  assert.deepEqual(shape(out).filter((item) => item !== "usage"), ["contextUsage", "call:c1", "result:c1", "steered", "text:7 * 6 = 42", "contextUsage", "done"]);
});

test("N1 steer boundary: a model call that ends right after the steer, with tool calls only, splits at its usage_update; a turn that ends first still gets its steered before done", () => {
  const m = mapper();
  m.started({ sessionId: "s", model: "m", cwd: "/w" });
  let out = [];
  m.prompt(1);
  out.push(...m.update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "a" } }));
  m.prompt(2);
  out.push(...m.reply(1, { stopReason: "end_turn" }));
  out.push(...m.update({ sessionUpdate: "usage_update", used: 100, size: 1000 }));
  out.push(...m.update({ sessionUpdate: "usage_update", used: 200, size: 1000 }));
  out.push(...m.update({ sessionUpdate: "tool_call", toolCallId: "c2", name: "read_file", args: { Path: "/w/x" }, status: "in_progress" }));
  out.push(...m.reply(2, { stopReason: "end_turn" }));
  assert.deepEqual(shape(out).filter((item) => item !== "usage"), ["text:a", "contextUsage", "steered", "contextUsage", "call:c2", "done"]);
  // No model call after the steer at all: the boundary is the turn's end, before done.
  out = [];
  m.prompt(3);
  out.push(...m.update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "b" } }));
  m.prompt(4);
  out.push(...m.reply(3, { stopReason: "end_turn" }));
  out.push(...m.update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "c" } }));
  out.push(...m.reply(4, { stopReason: "end_turn" }));
  assert.deepEqual(shape(out).filter((item) => item !== "usage"), ["text:b", "text:c", "steered", "done"]);
});

test("agy turns: a prompt error ends the turn errored; a stray reply says nothing", () => {
  const m = mapper();
  m.prompt(5);
  assert.deepEqual(m.reply(99, { stopReason: "end_turn" }), []);
  const lines = m.replyError(5, "boom");
  assert.deepEqual(lines.map((line) => line.event.type), ["error", "done"]);
  assert.equal(lines[1].event.status, "errored");
});

test("agy tool kinds: every toolKinds case of the vector", () => {
  for (const item of agy.toolKinds) {
    const got = agyToolCall(item.tool, item.input, item.servers ?? []);
    if (item.expect.cypherTool) {
      const input = Object.fromEntries(Object.entries(item.input).filter(([key]) => key !== "toolSummary"));
      assert.deepEqual(got, piTypedCall(item.expect.cypherTool, input, []), item.tool);
    } else if (item.expect.kind === "unknown") {
      // The vector names the kind; the row's input is the call's args without agy's label (tool-kinds-v1.json).
      assert.deepEqual({ kind: got.kind, name: got.name }, item.expect, item.tool);
      assert.deepEqual(got.input, Object.fromEntries(Object.entries(item.input).filter(([key]) => key !== "toolSummary")), item.tool);
    } else assert.deepEqual(got, item.expect, item.tool);
  }
});

test("agy tool kinds: the runtime: agy rows of tool-kinds-v1.json", () => {
  const rows = kinds.cases.filter((row) => row.runtime === "agy");
  // Every tool-kinds-v1 agy row has its agy-acp-v1 toolKinds case. The R4 rows (2026-12-10) are only in
  // agy-acp-v1.json so far: tool-kinds-v1.json is shared with the Rust and iOS suites (another step's file).
  const cases = new Set(agy.toolKinds.map((item) => item.tool));
  for (const row of rows) assert.ok(cases.has(row.tool), `${row.tool}: a toolKinds case in agy-acp-v1.json`);
  for (const row of rows) assert.deepEqual(agyToolCall(row.tool, row.input, row.mcpServers ?? []), row.expect, row.name);
  // The row id: the call's own toolCallId, or the one the row names (the live plan's LIVE_PLAN_TOOL_ID).
  for (const row of rows) assert.equal(agyToolRow("call_x", row.tool, row.input, row.mcpServers ?? []).id, row.toolCallId ?? "call_x", row.name);
});

test("agy update_steps: the recorded frames (agy-update-steps-v1.json) are the live plan: one row under acp-plan, each call refreshing it, each result only resolving it (no output)", () => {
  const m = mapper();
  const lines = steps.frames.flatMap(({ frame }) => m.update(frame.params.update));
  assert.deepEqual(lines, steps.expect);
  assert.ok(lines.every((line) => line.event.id === LIVE_PLAN_TOOL_ID));
  // agy sent no ACP `plan` update in the recording: the tool is the plan's one source.
  assert.equal(steps.updateKinds.plan, undefined);
});

test("agy update_steps: an ACP `plan` update never adds a second plan (the tool is the one source)", () => {
  const m = mapper();
  assert.deepEqual(m.update({ sessionUpdate: "plan", entries: [{ content: "a", status: "pending", priority: "medium" }] }), []);
});

test("agy update_steps: a failed plan call resolves the plan row as failed with no output; other calls' results are their own", () => {
  const m = mapper();
  const args = { steps: [{ title: "A", status: "in_progress" }] };
  m.update({ sessionUpdate: "tool_call", toolCallId: "p1", name: "update_steps", args, status: "in_progress" });
  assert.deepEqual(
    m.update({ sessionUpdate: "tool_call_update", toolCallId: "p1", name: "update_steps", args, status: "failed", rawOutput: "boom" }).map((line) => line.event),
    [{ type: "toolResult", id: LIVE_PLAN_TOOL_ID, isError: true, output: null }],
  );
  m.update({ sessionUpdate: "tool_call", toolCallId: "r1", name: "read_file", args: { Path: "/a" }, status: "in_progress" });
  const result = m.update({ sessionUpdate: "tool_call_update", toolCallId: "r1", name: "read_file", args: { Path: "/a" }, status: "completed", rawOutput: "x" });
  assert.deepEqual(result.map((line) => [line.event.type, line.event.id]), [["toolResult", "r1"]]);
});

test("agy update_steps: every plan tool is allowed by the policy table without asking (as Claude's TodoWrite)", () => {
  for (const tool of Object.keys(AGY_PLAN_TOOLS)) assert.deepEqual(AGY_POLICY_TOOLS[tool], { as: "allow" }, tool);
  for (const row of agy.toolKinds.filter((item) => AGY_PLAN_TOOLS[item.tool])) assert.equal(row.policy, "allow", row.tool);
});

test("agy tool kinds: a server name with `_` is split by the longest listed server", () => {
  assert.deepEqual(agyToolCall("mcp_my_srv_do_it", { a: 1 }, ["my", "my_srv"]), { kind: "mcp", server: "my_srv", tool: "do_it", input: { a: 1 } });
  assert.deepEqual(agyToolCall("mcp_unknown_x", {}, []), { kind: "unknown", name: "mcp_unknown_x", input: {} });
});

test("agy command output: exit code then agy's output section, CRLF folded", () => {
  assert.equal(commandOutput({ output: "Command exited with code 2.\n\nCommand output:\nbad\r\n", exit_code: 2 }), "exit 2\nbad\n");
  assert.equal(commandOutput({ output: "Command exited with code 0.\n\nNo output from the command.", exit_code: 0 }), "exit 0\n");
});

// Audit A10: two steers queued while the first answer streams. agy reads one queued prompt per model call, so
// each Steered line falls before its own answer; before, both fell together and the answers ran into one list.
test("A10: two queued steers: each boundary before its own answer, one per model call; the result keeps the answers apart", () => {
  const m = mapper();
  m.started({ sessionId: "s", model: "m", cwd: "/w" });
  const out = [];
  const chunk = (text) => out.push(...m.update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text } }));
  const callEnd = (used) => out.push(...m.update({ sessionUpdate: "usage_update", used, size: 1048576 }));
  m.prompt(1);
  chunk("1. one\n2. two\n");
  m.prompt(2);
  m.prompt(3);
  out.push(...m.reply(1, { stopReason: "end_turn" }));
  out.push(...m.reply(2, { stopReason: "end_turn" }));
  chunk("3. three\n");
  callEnd(13000);
  chunk("1. one\n2. two");
  callEnd(13100);
  chunk("1. un\n2. deux");
  callEnd(13200);
  out.push(...m.reply(3, { stopReason: "end_turn" }));
  assert.deepEqual(shape(out).filter((item) => item !== "usage" && item !== "contextUsage"), [
    "text:1. one\n2. two\n", "text:3. three\n", "steered", "text:1. one\n2. two", "steered", "text:1. un\n2. deux", "done",
  ]);
  assert.equal(out.at(-1).event.result, "1. one\n2. two\n3. three\n\n\n1. one\n2. two\n\n1. un\n2. deux");
});

// Audit A14a: on agy a subagent runs in the background unless the call says async=false; the chip's input carries
// that default so the clients (crates/proto view/tool_chips.rs reads `async`) show a started run, not a finished one.
test("A14a: Cypher's subagent called without async is a background run in the chip's input; async=false stays sync", () => {
  const background = agyToolCall("mcp_cypher_subagent", { agent: "research", task: "look" }, []);
  assert.equal(background.input?.async ?? background.async, true, JSON.stringify(background));
  const sync = agyToolCall("mcp_cypher_subagent", { agent: "research", task: "look", async: false }, []);
  assert.equal(sync.input?.async ?? sync.async, false);
  const lazy = agyToolCall("call_mcp_tool", { ServerName: "cypher", ToolName: "subagent", Arguments: { agent: "a", task: "t" } }, []);
  assert.equal(lazy.input?.async ?? lazy.async, true, "the lazy form as well");
  const bash = agyToolCall("mcp_cypher_bash", { command: "ls" }, []);
  assert.ok(!("async" in (bash.input ?? bash)), "no other tool gets it");
});

test("call_mcp_tool drops agy's toolSummary label inside Arguments as well as on the wrapper", () => {
  assert.deepEqual(
    agyToolCall("call_mcp_tool", { ServerName: "cypher", ToolName: "list_projects", Arguments: { toolSummary: "List projects" }, toolSummary: "Call MCP" }, []),
    { kind: "unknown", name: "list_projects", input: {} },
  );
  assert.deepEqual(
    agyToolCall("call_mcp_tool", { ServerName: "github", ToolName: "create_issue", Arguments: { title: "bug", toolSummary: "Create" } }, ["github"]),
    { kind: "mcp", server: "github", tool: "create_issue", input: { title: "bug" } },
  );
});

test("codemode results drop their status header (eager mcp_cypher_codemode and lazy call_mcp_tool; multi-part, concatenated, rawOutput, silent, failed); non-codemode tools are untouched", () => {
  // Direct helper checks.
  assert.equal(withoutCodemodeHeader("Script completed\nWall time 0.1 seconds\nOutput:\n\nversion 1"), "version 1");
  assert.equal(withoutCodemodeHeader("Script completed\nWall time 0.1 seconds\nOutput:\nversion 1"), "version 1");
  assert.equal(withoutCodemodeHeader("Script completed\nWall time 0.0 seconds\nOutput:\n"), null);
  assert.equal(withoutCodemodeHeader("Script completed\nWall time 0.0 seconds\nOutput:"), null);
  assert.equal(withoutCodemodeHeader("Script failed\nWall time 0.0 seconds\nOutput:\n\nScript error:\nTypeError: not a function"), "Script error:\nTypeError: not a function");
  assert.equal(withoutCodemodeHeader("Script completed\nWall time 0.1 seconds\nOutput:\n\nfoo\nOutput:\n"), "foo\nOutput:\n");
  assert.equal(withoutCodemodeHeader("Script completed\nall good"), "Script completed\nall good");

  const m = mapper();
  const textPart = (text) => ({ type: "content", content: { type: "text", text } });
  const runCase = (id, name, args, resultUpdate) => {
    m.update({ sessionUpdate: "tool_call", toolCallId: id, name, args, status: "in_progress" });
    return m.update({ sessionUpdate: "tool_call_update", toolCallId: id, name, args, ...resultUpdate }).find((line) => line.event.type === "toolResult").event;
  };

  // 1. Eager mcp_cypher_codemode: multi-part content (header is part 0).
  assert.deepEqual(
    runCase("cm_multi", "mcp_cypher_codemode", { code: "return 1" }, {
      status: "completed",
      content: [textPart("Script completed\nWall time 0.1 seconds\nOutput:\n"), textPart("version 1")],
    }),
    { type: "toolResult", id: "cm_multi", isError: false, output: "version 1" },
  );

  // 2. Eager mcp_cypher_codemode: single concatenated text (agy joins parts with \n -> Output:\n\n...).
  assert.deepEqual(
    runCase("cm_concat", "mcp_cypher_codemode", { code: "return 1" }, {
      status: "completed",
      content: [textPart("Script completed\nWall time 0.2 seconds\nOutput:\n\nversion 2")],
      rawOutput: "Script completed\nWall time 0.2 seconds\nOutput:\n\nversion 2",
    }),
    { type: "toolResult", id: "cm_concat", isError: false, output: "version 2" },
  );

  // 3. Eager mcp_cypher_codemode: rawOutput string only (no content array).
  assert.deepEqual(
    runCase("cm_raw", "mcp_cypher_codemode", { code: "return 3" }, {
      status: "completed",
      rawOutput: "Script completed\nWall time 0.3 seconds\nOutput:\n\nversion 3",
    }),
    { type: "toolResult", id: "cm_raw", isError: false, output: "version 3" },
  );

  // 4. Silent script (multi-part header-only AND single rawOutput header-only) -> output: null.
  assert.deepEqual(
    runCase("cm_silent_multi", "mcp_cypher_codemode", { code: "" }, {
      status: "completed",
      content: [textPart("Script completed\nWall time 0.0 seconds\nOutput:\n")],
      rawOutput: "Script completed\nWall time 0.0 seconds\nOutput:\n",
    }),
    { type: "toolResult", id: "cm_silent_multi", isError: false, output: null },
  );
  assert.deepEqual(
    runCase("cm_silent_raw", "mcp_cypher_codemode", { code: "" }, {
      status: "completed",
      rawOutput: "Script completed\nWall time 0.0 seconds\nOutput:\n",
    }),
    { type: "toolResult", id: "cm_silent_raw", isError: false, output: null },
  );

  // 5. Failed script keeps Script error:... (both multi-part and single concatenated).
  assert.deepEqual(
    runCase("cm_fail_multi", "mcp_cypher_codemode", { code: "x()" }, {
      status: "failed",
      content: [textPart("Script failed\nWall time 0.0 seconds\nOutput:\n"), textPart("Script error:\nTypeError: not a function")],
    }),
    { type: "toolResult", id: "cm_fail_multi", isError: true, output: "Script error:\nTypeError: not a function" },
  );
  assert.deepEqual(
    runCase("cm_fail_concat", "mcp_cypher_codemode", { code: "x()" }, {
      status: "failed",
      content: [textPart("Script failed\nWall time 0.1 seconds\nOutput:\n\npartial\nScript error:\nError: boom")],
    }),
    { type: "toolResult", id: "cm_fail_concat", isError: true, output: "partial\nScript error:\nError: boom" },
  );

  // 6. Lazy call_mcp_tool codemode: strips header identically.
  assert.deepEqual(
    runCase("cm_lazy_concat", "call_mcp_tool", { ServerName: "cypher", ToolName: "codemode", Arguments: { code: "return 'ok'" } }, {
      status: "completed",
      content: [textPart("Script completed\nWall time 0.1 seconds\nOutput:\n\nok")],
    }),
    { type: "toolResult", id: "cm_lazy_concat", isError: false, output: "ok" },
  );
  assert.deepEqual(
    runCase("cm_lazy_silent", "call_mcp_tool", { ServerName: "cypher", ToolName: "codemode", Arguments: { code: "" } }, {
      status: "completed",
      content: [textPart("Script completed\nWall time 0.0 seconds\nOutput:\n")],
    }),
    { type: "toolResult", id: "cm_lazy_silent", isError: false, output: null },
  );

  // 7. Non-codemode tools (native read_file, Cypher bash, owner MCP tool named codemode) are left untouched!
  const headerLike = "Script completed\nWall time 0.1 seconds\nOutput:\n\nversion 1";
  assert.deepEqual(
    runCase("read_1", "read_file", { Path: "/w/log.txt" }, { status: "completed", content: [textPart(headerLike)] }),
    { type: "toolResult", id: "read_1", isError: false, output: headerLike },
  );
  assert.deepEqual(
    runCase("bash_1", "mcp_cypher_bash", { command: "cat log.txt" }, { status: "completed", content: [textPart(headerLike)] }),
    { type: "toolResult", id: "bash_1", isError: false, output: headerLike },
  );
  assert.deepEqual(
    runCase("owner_cm", "mcp_github_codemode", {}, { status: "completed", content: [textPart(headerLike)] }),
    { type: "toolResult", id: "owner_cm", isError: false, output: headerLike },
  );
});

test("1.5.28+ per-turn messageId capture: latest chunk messageId is snapshotted per segment across steers and turns", () => {
  const m = mapper();
  m.started({ sessionId: "s", model: "m", cwd: "/w" });

  // Single turn with thought + multiple message chunks: latest messageId wins.
  m.prompt(1);
  m.update({ sessionUpdate: "agent_thought_chunk", messageId: "step-1", content: { type: "text", text: "hmm" } });
  m.update({ sessionUpdate: "agent_message_chunk", messageId: "step-2", content: { type: "text", text: "hello" } });
  m.update({ sessionUpdate: "agent_message_chunk", messageId: "step-3", content: { type: "text", text: " world" } });
  m.reply(1, { stopReason: "end_turn" });
  assert.equal(m.takeAgyMessageId(), "step-3");
  assert.equal(m.takeAgyMessageId(), undefined);

  // Mid-turn steer: segment 1 snapshots step-5 BEFORE segment 2's step-8 chunk arrives.
  m.prompt(2);
  m.update({ sessionUpdate: "agent_message_chunk", messageId: "step-5", content: { type: "text", text: "first part" } });
  m.prompt(3);
  m.reply(2, { stopReason: "end_turn" });
  m.update({ sessionUpdate: "usage_update", used: 100, size: 1000 });
  const steerLines = m.update({ sessionUpdate: "agent_message_chunk", messageId: "step-8", content: { type: "text", text: "second part" } });
  assert.equal(steerLines[0].event.type, "steered");
  assert.equal(m.takeAgyMessageId(), "step-5", "steered boundary captures previous segment's messageId");
  m.reply(3, { stopReason: "end_turn" });
  assert.equal(m.takeAgyMessageId(), "step-8", "turn end captures second segment's messageId");
  assert.equal(m.takeAgyMessageId(), undefined);

  // Parked send boundary pushes undefined and stays in sync.
  m.parkedSend();
  assert.equal(m.takeAgyMessageId(), undefined);
});

test("plugin 1.0.3 cypher-antigravity_cypher prefix maps Cypher tools identically to legacy mcp_cypher_ (eager and lazy)", () => {
  assert.deepEqual(
    agyToolCall("mcp_cypher-antigravity_cypher_bash", { command: "ls", toolSummary: "List" }, []),
    { kind: "exec", command: "ls" },
  );
  assert.deepEqual(
    agyToolCall("mcp_cypher-antigravity_cypher_wait", { label: "PR #186 CI", command: "gh pr checks 186", toolSummary: "Wait CI" }, []),
    { kind: "unknown", name: "wait", input: { label: "PR #186 CI", command: "gh pr checks 186" } },
  );
  assert.deepEqual(
    agyToolCall(
      "call_mcp_tool",
      { ServerName: "cypher-antigravity_cypher", ToolName: "wait", Arguments: { label: "cargo test", pid: 42 } },
      [],
    ),
    { kind: "unknown", name: "wait", input: { label: "cargo test", pid: 42 } },
  );
});
