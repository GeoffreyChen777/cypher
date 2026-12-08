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

import { AgyMapper, commandOutput } from "./mapper.ts";
import { agyToolCall } from "./tool-kinds.ts";
import { piTypedCall } from "../claude-driver/tool-kinds.ts";

const here = dirname(fileURLToPath(import.meta.url));
const vectors = join(here, "..", "..", "protocol", "vectors");
const agy = JSON.parse(readFileSync(join(vectors, "agy-acp-v1.json"), "utf8"));
const kinds = JSON.parse(readFileSync(join(vectors, "tool-kinds-v1.json"), "utf8"));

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
  const first = m.reply(1, { stopReason: "end_turn" });
  assert.equal(first[0].event.type, "steered");
  assert.equal(first[0].event.assistantMessageId, "msg-1");
  assert.equal(first[0].event.nextAssistantMessageId, "msg-2");
  m.update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "two" } });
  const last = m.reply(2, { stopReason: "end_turn" });
  assert.equal(last.at(-1).event.result, "one two");
  assert.equal(m.turnOpen, false);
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
  assert.ok(rows.length >= agy.toolKinds.length, "every vector toolKinds case has a tool-kinds row");
  for (const row of rows) assert.deepEqual(agyToolCall(row.tool, row.input, row.mcpServers ?? []), row.expect, row.name);
});

test("agy tool kinds: a server name with `_` is split by the longest listed server", () => {
  assert.deepEqual(agyToolCall("mcp_my_srv_do_it", { a: 1 }, ["my", "my_srv"]), { kind: "mcp", server: "my_srv", tool: "do_it", input: { a: 1 } });
  assert.deepEqual(agyToolCall("mcp_unknown_x", {}, []), { kind: "unknown", name: "mcp_unknown_x", input: {} });
});

test("agy command output: exit code then agy's output section, CRLF folded", () => {
  assert.equal(commandOutput({ output: "Command exited with code 2.\n\nCommand output:\nbad\r\n", exit_code: 2 }), "exit 2\nbad\n");
  assert.equal(commandOutput({ output: "Command exited with code 0.\n\nNo output from the command.", exit_code: 0 }), "exit 0\n");
});
