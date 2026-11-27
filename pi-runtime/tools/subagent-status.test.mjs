// The Subagents inspector's board (`subagent-status.ts`, pi-agent-squad's `cypher-status.ts`
// moved): the snapshots it publishes for one scripted parent are exactly
// protocol/vectors/subagent-status-v1.json `board` (which the Pi harness's parser, the shipped
// desktop decoder and iOS read back), its bounds, and Pi's sink.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { CYPHER_SUBAGENT_STATUS_KEY, CypherStatusPublisher, piStatusSink, serializeSnapshot, subagentStatusEvent } from "./subagent-status.ts";

const here = dirname(fileURLToPath(import.meta.url));
const vector = JSON.parse(readFileSync(join(here, "..", "..", "protocol", "vectors", "subagent-status-v1.json"), "utf8"));

/** Run `fn` with a fixed clock that the test moves. */
function withClock(fn) {
  const real = Date.now;
  const clock = { now: 0 };
  Date.now = () => clock.now;
  try {
    return fn(clock);
  } finally {
    Date.now = real;
  }
}

test("the board publishes the vector's snapshots, step by step", () => {
  withClock((clock) => {
    const sent = [];
    const board = new CypherStatusPublisher();
    board.attach((text) => sent.push(text));
    for (const [index, step] of vector.board.entries()) {
      if (step.at !== undefined) clock.now = step.at;
      const before = sent.length;
      if (step.op === "start") board.start(step.run);
      else if (step.op === "linkChild") board.linkChild(step.runId, step.childChatId);
      else if (step.op === "observe") board.observeChildEvent(step.runId, step.event);
      else if (step.op === "finish") board.finish(step.runId, step.status, step.detail);
      else if (step.op === "shutdown") board.shutdown();
      const published = sent.length > before ? sent.at(-1) : null;
      assert.equal(published ?? null, step.published, `step ${index + 1} (${step.op})`);
    }
  });
});

test("the vector's valid snapshots are what the board serializes", () => {
  for (const row of vector.snapshots.filter((row) => row.runs && row.runs.length)) {
    assert.equal(serializeSnapshot(row.runs), row.text, row.name);
  }
});

test("a snapshot over 64KiB drops the progress tails, then the settled runs, never a live run", () => {
  const run = (id, status, progress) => ({ runId: id, agent: "a", task: "t".repeat(400), mode: "async", status, startedAt: 1, updatedAt: 1, progress });
  const runs = [...Array.from({ length: 16 }, (_, i) => run(`live-${i}`, "running", "p".repeat(4000))), ...Array.from({ length: 16 }, (_, i) => run(`done-${i}`, "done", "p".repeat(4000)))];
  const text = serializeSnapshot(runs);
  assert.ok(Buffer.byteLength(text) <= 64 * 1024);
  const kept = JSON.parse(text).runs;
  assert.ok(kept.every((r) => r.progress === undefined), "progress went first");
  assert.equal(kept.length, 32, "both kinds fit once the tails are gone");
});

test("Pi's sink is `ctx.ui.setStatus` in RPC mode only; without a sink nothing is published", () => {
  const calls = [];
  const ui = { setStatus: (key, text) => calls.push([key, text]) };
  assert.equal(piStatusSink({ mode: "tui", ui }), undefined, "a terminal keeps its own widget");
  assert.equal(piStatusSink(undefined), undefined);
  const sink = piStatusSink({ mode: "rpc", ui });
  sink("x");
  sink(undefined);
  assert.deepEqual(calls, [[CYPHER_SUBAGENT_STATUS_KEY, "x"], [CYPHER_SUBAGENT_STATUS_KEY, undefined]]);
  assert.equal(CYPHER_SUBAGENT_STATUS_KEY, "cypher.subagents.v1");

  const board = new CypherStatusPublisher();
  board.attach(undefined);
  board.start({ runId: "r", agent: "a", task: "t", mode: "sync" });
  assert.equal(board.snapshot().runs.length, 1, "the ledger still keeps the run");
  board.shutdown();
});

test("the Claude driver's board: the very `subagentStatus` event the Pi harness makes of each snapshot", () => {
  for (const row of vector.snapshots.filter((row) => row.runs)) {
    assert.deepEqual(subagentStatusEvent(row.text.trim() ? row.text : undefined), { type: "subagentStatus", runs: row.runs }, row.name);
  }
});
