// Claude Code's Artifacts tools (policy/claude-artifacts.ts, docs/development/claude-sdk-artifacts.md):
// the table against the server as a signed-in chat sees it (fixtures/claude-artifacts-tools.json,
// recorded by fixtures/record-artifacts.mjs), a recorded signed-in init through the driver, and how
// the policy decides each use. The bundled SDK against the recording needs the SDK installed, so it
// is artifacts.staged.test.mjs (this file runs in CI's runtime lane, which has no install).
//
// A sign-in is needed only to record. Without one the server never appears (so the staged suite
// cannot see it); the staged test catches an SDK change instead: another CLI than the one recorded fails
// "the recorded CLI is the bundled one" until someone re-records and classifies the tools.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { ARTIFACT_ALLOWED, ARTIFACT_BUILTINS_OFF, ARTIFACT_DISALLOWED, ARTIFACT_TOOLS, ARTIFACTS_PREFIX, ARTIFACTS_SWITCH, asksEveryCall } from "../policy/claude-artifacts.ts";
import { permissionCard, TOOL_CARDS, toolCardRow, toolLabel, toolTargets } from "../policy/card.ts";
import { chatPermissions } from "./claude-host.ts";
import { BUILTIN_TOOLS, DISALLOWED_TOOLS, Driver } from "./driver.ts";

const here = dirname(fileURLToPath(import.meta.url));
const recorded = JSON.parse(readFileSync(join(here, "fixtures", "claude-artifacts-tools.json"), "utf8"));
const scratch = mkdtempSync(join(tmpdir(), "cypher-claude-artifacts-"));
const tick = () => new Promise((resolve) => setImmediate(resolve));

test("the table classifies exactly the tools the server lists (recorded signed in), each allowed or off", () => {
  const table = ARTIFACT_TOOLS.map((row) => row.name).sort();
  assert.equal(new Set(table).size, table.length, "one row per tool");
  const server = recorded.tools.map((tool) => tool.name).sort();
  assert.deepEqual(
    { unclassified: server.filter((name) => !table.includes(name)), notListed: table.filter((name) => !server.includes(name)) },
    { unclassified: [], notListed: [] },
    "every tool of the recorded server has a row in policy/claude-artifacts.ts, and every row a tool",
  );
  for (const row of ARTIFACT_TOOLS) {
    assert.ok(Boolean(row.use) !== Boolean(row.off), `${row.name}: allowed (use) or off, not both`);
    if (row.use) assert.ok(row.en && row.zh, `${row.name}: card titles in both languages`);
  }
  // Every tool the init offers on the recorded CLI is offered to Cypher or removed by it.
  for (const name of recorded.initTools.filter((name) => name.startsWith(ARTIFACTS_PREFIX))) {
    assert.ok(ARTIFACT_ALLOWED.includes(name) || ARTIFACT_DISALLOWED.includes(name), name);
  }
});

test("the driver removes every off tool and offers none of them; signed out, the old comment and data built-ins too", () => {
  for (const name of [...ARTIFACT_DISALLOWED, ...ARTIFACT_BUILTINS_OFF]) assert.ok(DISALLOWED_TOOLS.includes(name), name);
  for (const name of ARTIFACT_ALLOWED) assert.ok(!DISALLOWED_TOOLS.includes(name), name);
  assert.equal(ARTIFACT_ALLOWED.length + ARTIFACT_DISALLOWED.length, ARTIFACT_TOOLS.length);
  assert.deepEqual(
    ARTIFACT_TOOLS.filter((row) => row.use).map((row) => row.name).sort(),
    ["copy_asset", "copy_file", "create_from_type", "delete_artifact", "delete_asset", "describe_capabilities", "describe_type", "edit_version", "get_artifact", "guide", "list_artifacts", "list_assets", "list_files", "list_types", "pin_artifact", "publish_files", "publish_version", "read_artifact", "read_asset", "read_declaration", "read_file", "read_shared_artifact", "unpin_artifact", "upload_asset"],
    "the owner's decision (2026-12-12): what an old Artifact call could do, without declare_capabilities",
  );
  assert.deepEqual([ARTIFACT_ALLOWED.length, ARTIFACT_DISALLOWED.length], [24, 18]);
  // Owner, 2026-12-12: a page's connectors, uploads and database are wider than the old tool.
  assert.ok(DISALLOWED_TOOLS.includes(`${ARTIFACTS_PREFIX}declare_capabilities`));
  assert.ok(!ARTIFACT_ALLOWED.includes(`${ARTIFACTS_PREFIX}declare_capabilities`));
});

test("card: every allowed tool has its row (claude.ai), titled from its input", () => {
  for (const name of ARTIFACT_ALLOWED) {
    const row = TOOL_CARDS.find((card) => card.tool === name);
    assert.ok(row, name);
    assert.deepEqual(toolTargets(name, {}).map((target) => target.value), ["claude.ai"], name);
  }
  assert.equal(toolCardRow(`${ARTIFACTS_PREFIX}publish_files`, { files: [{ as: "index.html", path: "/w/out/report.html" }] }).en, "Publish `report.html` on claude.ai");
  assert.equal(toolCardRow(`${ARTIFACTS_PREFIX}publish_files`, { title: "Q4 numbers", files: [] }).en, "Publish `Q4 numbers` on claude.ai");
  // Claude Code's scratch path reads by its file name (permission-runtime-gaps item 5; fixed by the formal layout, 8791ea93).
  const scratchPath = "/private/tmp/claude-501/-Users-someone-Developer-app/4295f54d-2ad7-4309-b842-7abedca19b79/scratchpad/q4-report.html";
  assert.equal(toolCardRow(`${ARTIFACTS_PREFIX}publish_files`, { files: [{ path: scratchPath }] }).en, "Publish `q4-report.html` on claude.ai");
  assert.equal(toolCardRow("Artifact", { action: "publish", file_path: scratchPath }).en, "Publish `q4-report.html` on claude.ai");
  assert.equal(toolCardRow(`${ARTIFACTS_PREFIX}delete_artifact`, { slug: "UeHA", artifact_title: "Old page" }).category, "deletes-remote");
  assert.equal(toolCardRow(`${ARTIFACTS_PREFIX}delete_artifact`, { slug: "UeHA", artifact_title: "Old page" }).en, "Delete published artifact `Old page` on claude.ai");
  assert.equal(toolCardRow(`${ARTIFACTS_PREFIX}list_artifacts`, {}).zh, "列出 claude.ai 上的 Artifact");
  assert.equal(toolCardRow(`${ARTIFACTS_PREFIX}db_write`, {}).category, "uses-tool", "an off tool has no row of its own");
  assert.ok(!TOOL_CARDS.some((card) => card.tool === `${ARTIFACTS_PREFIX}declare_capabilities`), "declare_capabilities is off: no row");
});

test("card: the tool is named as the transcript names it, never by its wire name (permission-runtime-gaps item 5)", () => {
  const here = dirname(fileURLToPath(import.meta.url));
  const display = JSON.parse(readFileSync(join(here, "..", "..", "protocol", "vectors", "tool-display-v1.json"), "utf8"));
  // The fallback rule's cases that no catalogue row names (a row's own label is the catalogue's, not this rule's).
  for (const item of display.fallback.cases.filter((row) => row.icon === "tool" || row.icon === "mcp")) {
    const got = toolLabel(item.name);
    assert.deepEqual([got.label, got.server ?? ""], [item.label, item.detail], item.name);
  }
  const cards = JSON.parse(readFileSync(join(here, "..", "..", "protocol", "vectors", "permission-card-v1.json"), "utf8"));
  const base = cards.cases.find((row) => row.name.startsWith("Claude built-in: Artifact delete")).facts;
  for (const name of ARTIFACT_ALLOWED) {
    const card = permissionCard({ ...base, tool: name, toolRow: toolCardRow(name, { slug: "UeHA", artifact_title: "Old page" }) });
    for (const lang of ["en", "zh"]) {
      const text = JSON.stringify(card.text[lang]);
      assert.ok(!text.includes(name) && !text.includes("mcp__"), `${name} (${lang}): ${text.slice(0, 200)}`);
    }
    assert.match(JSON.stringify(card.text.en.relation), new RegExp(`via ${toolLabel(name).label} \\(claude-artifacts\\)`), name);
  }
  // Removed from disallowedTools: no CLI 2.1.346 built-in; BUILTIN_TOOLS is the allowlist.
  for (const name of ["BashOutput", "MultiEdit", "LS", "SlashCommand"]) assert.ok(!DISALLOWED_TOOLS.includes(name), name);
  for (const name of ["read_declaration", "describe_capabilities"]) assert.ok(ARTIFACT_ALLOWED.includes(`${ARTIFACTS_PREFIX}${name}`), `${name} stays allowed`);
});

// --- The driver over a fake query() ---------------------------------------------------------

function fakeZ() {
  const chain = () => {
    const node = new Proxy(function () {}, { get: (_target, key) => (key === "then" ? undefined : () => node), apply: () => node });
    return node;
  };
  return new Proxy({}, { get: () => () => chain() });
}

function harness(overrides = {}) {
  const state = { options: undefined, closed: false };
  const queue = [];
  let wake;
  state.feed = (...messages) => {
    queue.push(...messages);
    wake?.();
  };
  const query = ({ prompt, options }) => {
    state.options = options;
    (async () => {
      for await (const _ of prompt);
    })();
    return {
      async *[Symbol.asyncIterator]() {
        while (!state.closed) {
          while (queue.length) yield queue.shift();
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
  const out = [];
  const driver = new Driver({
    query,
    sdk: { z: fakeZ(), tool: (name) => ({ name }), createSdkMcpServer: (options) => ({ type: "sdk", name: options.name, instance: {} }) },
    write: (frame) => out.push(JSON.parse(JSON.stringify(frame))),
    versions: { sdk: recorded.sdk, cli: recorded.cli },
    tools: async () => [],
    permissions: () => ({ async syncLevel() {}, enforcing: false, floorOnly: false, config: { judge: {} }, useHost() {}, reload() {}, setTurn() {}, async stopProxy() {} }),
    pidFile: join(scratch, `pids-${Math.random()}.jsonl`),
    exit: (code) => out.push({ type: "exit", code }),
    ...overrides,
  });
  const events = () => out.filter((frame) => frame.type === "event").map((frame) => frame.event);
  return { driver, state, out, events };
}

const init = (tools) => ({ type: "system", subtype: "init", session_id: "sess-a", model: "claude-haiku-5-5", cwd: scratch, tools, slash_commands: [] });

test("a signed-in init as recorded, minus what disallowedTools removes, starts the chat", async () => {
  const { driver, state, events } = harness();
  await driver.handle({ type: "start", config: { cwd: scratch } });
  assert.ok(state.options.tools.includes(ARTIFACTS_SWITCH));
  const offered = recorded.initTools.filter((name) => !state.options.disallowedTools.includes(name));
  assert.equal(offered.filter((name) => name.startsWith(ARTIFACTS_PREFIX)).length, ARTIFACT_ALLOWED.length);
  await driver.handle({ type: "send", uuid: "u-1", text: "hi" });
  state.feed(init(offered));
  await tick();
  await tick();
  assert.ok(!events().some((event) => event.type === "error" || event.type === "done"), JSON.stringify(events()));
  assert.ok(events().some((event) => event.type === "sessionStarted"));
  await driver.close();
});

test("a signed-out init as recorded (no server; 2.1.321's built-ins), minus what disallowedTools removes, starts the chat", async () => {
  const { driver, state, events } = harness();
  await driver.handle({ type: "start", config: { cwd: scratch } });
  const offered = recorded.signedOutInitTools.filter((name) => !state.options.disallowedTools.includes(name));
  assert.deepEqual(offered, ["Artifact", "Glob", "Read", "WebFetch", "WebSearch"]);
  await driver.handle({ type: "send", uuid: "u-1", text: "hi" });
  state.feed(init(offered));
  await tick();
  await tick();
  assert.ok(!events().some((event) => event.type === "error" || event.type === "done"), JSON.stringify(events()));
  // Without the two names in disallowedTools the chat would not start (the 2.1.346 signed-out init above).
  const { driver: bare, state: bareState, events: bareEvents } = harness();
  await bare.handle({ type: "start", config: { cwd: scratch } });
  await bare.handle({ type: "send", uuid: "u-1", text: "hi" });
  bareState.feed(init(recorded.signedOutInitTools));
  await tick();
  await tick();
  assert.deepEqual(bareEvents().map((event) => event.type), ["error", "done"]);
  await driver.close();
});

test("an init that still offers an off tool, or one the table lacks, does not start", async () => {
  for (const stray of [`${ARTIFACTS_PREFIX}db_write`, `${ARTIFACTS_PREFIX}some_new_tool`]) {
    const { driver, state, events } = harness();
    await driver.handle({ type: "start", config: { cwd: scratch } });
    await driver.handle({ type: "send", uuid: "u-1", text: "hi" });
    state.feed(init([...ARTIFACT_ALLOWED, stray]));
    await tick();
    await tick();
    assert.deepEqual(events().map((event) => event.type), ["error", "done"], stray);
    assert.match(events()[0].message, new RegExp(stray));
  }
});

test("a profile list without Artifact offers none of its tools", async () => {
  const { driver, state, events } = harness();
  await driver.handle({ type: "start", config: { cwd: scratch, tools: ["Read"] } });
  assert.deepEqual(state.options.tools, ["Read"]);
  await driver.handle({ type: "send", uuid: "u-1", text: "hi" });
  state.feed(init(["Read", `${ARTIFACTS_PREFIX}read_artifact`]));
  await tick();
  await tick();
  assert.deepEqual(events().map((event) => event.type), ["error", "done"]);
});

test("policy: publish, delete and another person's page ask every call even at Full access with permission control off (D4); reads, pins as MCP tools; off tools are refused", async () => {
  const before = process.env.CYPHER_PERMISSION_LEVEL;
  process.env.CYPHER_PERMISSION_LEVEL = "full-access";
  try {
    const agentDir = join(scratch, `agent-${Math.random()}`);
    mkdirSync(agentDir, { recursive: true });
    const { driver, state, out } = harness({ permissions: (config) => chatPermissions({ agentDir, cwd: config.cwd, enabled: false }) });
    await driver.handle({ type: "start", config: { cwd: scratch } });
    const preToolUse = state.options.hooks.PreToolUse[0].hooks[0];
    let n = 0;
    for (const row of ARTIFACT_TOOLS) {
      const name = `${ARTIFACTS_PREFIX}${row.name}`;
      const id = `toolu_${++n}`;
      const asks = out.filter((frame) => frame.type === "policyAsk").length;
      const input = { slug: "UeHA", artifact_title: "Page" };
      const hook = await preToolUse({ hook_event_name: "PreToolUse", tool_name: name, tool_input: input }, id, {});
      const decision = hook.hookSpecificOutput.permissionDecision;
      if (!row.use) {
        assert.equal(decision, "deny", `${row.name}: off`);
        continue;
      }
      if (!asksEveryCall(row.use)) {
        assert.equal(decision, "allow", `${row.name}: as an MCP tool at Full access`);
        continue;
      }
      assert.equal(decision, "ask", row.name);
      const ask = out.filter((frame) => frame.type === "policyAsk").at(-1);
      assert.equal(out.filter((frame) => frame.type === "policyAsk").length, asks + 1, row.name);
      assert.equal(ask.toolUseId, id);
      const card = ask.questions[0].permission?.card?.text?.en;
      const title = card.title.map((part) => (part.code ? `\`${part.text}\`` : part.text)).join("");
      assert.equal(title, toolCardRow(name, input).en, `${row.name}: the card's title is its row's`);
      const decided = state.options.canUseTool(name, {}, { toolUseID: id });
      const label = row.use === "delete" ? "Deny" : "Allow once";
      const option = ask.questions[0].options.find((o) => o.startsWith(label)) ?? label;
      await driver.handle({ type: "answer", requestId: ask.requestId, answers: [{ questionId: ask.requestId, labels: [option] }] });
      assert.equal((await decided).behavior, row.use === "delete" ? "deny" : "allow", row.name);
    }
    const unknown = await preToolUse({ hook_event_name: "PreToolUse", tool_name: `${ARTIFACTS_PREFIX}some_new_tool`, tool_input: {} }, "toolu_x", {});
    assert.equal(unknown.hookSpecificOutput.permissionDecision, "deny", "a tool the table lacks is refused");
    await driver.close();
  } finally {
    if (before === undefined) delete process.env.CYPHER_PERMISSION_LEVEL;
    else process.env.CYPHER_PERMISSION_LEVEL = before;
  }
});

test("Artifact delete asks the owner even with permission control off at Full access (D4)", async () => {
  const before = process.env.CYPHER_PERMISSION_LEVEL;
  process.env.CYPHER_PERMISSION_LEVEL = "full-access";
  try {
    const agentDir = join(scratch, `agent-${Math.random()}`);
    mkdirSync(agentDir, { recursive: true });
    const { driver, state, out } = harness({ permissions: (config) => chatPermissions({ agentDir, cwd: config.cwd, enabled: false }) });
    await driver.handle({ type: "start", config: { cwd: scratch } });
    const preToolUse = state.options.hooks.PreToolUse[0].hooks[0];
    for (const [id, input, label, behavior] of [
      ["toolu_del", { action: "delete", url: "https://claude.ai/artifact/abc" }, "Deny", "deny"],
      ["toolu_pub", { file_path: join(scratch, "page.html") }, "Allow once", "allow"],
    ]) {
      const hook = await preToolUse({ hook_event_name: "PreToolUse", tool_name: "Artifact", tool_input: input }, id, {});
      assert.equal(hook.hookSpecificOutput.permissionDecision, "ask", id);
      const ask = out.filter((frame) => frame.type === "policyAsk").at(-1);
      assert.equal(ask.toolUseId, id);
      assert.match(ask.questions[0].question, /^Allow the agent to use Artifact\?/);
      if (id === "toolu_del") assert.match(ask.questions[0].question, /"action": "delete",\n  "url": "https:\/\/claude\.ai\/artifact\/abc"/);
      const decided = state.options.canUseTool("Artifact", input, { toolUseID: id });
      const option = ask.questions[0].options.find((o) => o.startsWith(label)) ?? label;
      await driver.handle({ type: "answer", requestId: ask.requestId, answers: [{ questionId: ask.requestId, labels: [option] }] });
      assert.equal((await decided).behavior, behavior, `${id}: ${ask.questions[0].options.join(" | ")}`);
    }
    await driver.close();
  } finally {
    if (before === undefined) delete process.env.CYPHER_PERMISSION_LEVEL;
    else process.env.CYPHER_PERMISSION_LEVEL = before;
  }
});
