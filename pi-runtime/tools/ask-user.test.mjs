// `ask_user` on both runtimes against pi-ask-user 0.17.2's own run on a Cypher-hosted Pi
// (docs/design/commands.md §4; fixtures/pi-ask-user-0.17.2.json, recorded by
// ask-user-fixture.mjs from the package before it was dropped): for every scenario the Pi
// adapter (extensions/cypher-ask-user.ts) opens the same dialogs, sends the same progress and
// returns the same result or error; the Claude driver asks the same questions the Pi harness
// builds from those dialogs (one `policyAsk` per stage) and the model reads the same text.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { runScenario, SCENARIOS } from "./ask-user-fixture.mjs";
import { allowCommentPreference, askUserTool, FREEFORM_SENTINEL } from "./ask-user.ts";
import { modelFacing } from "./tool.ts";
import cypherAskUser, { SKILLS_DIR } from "../extensions/cypher-ask-user.ts";
import { Driver } from "../claude-driver/driver.ts";
import { progress } from "../test-support/waits.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const fixture = JSON.parse(readFileSync(join(here, "fixtures", "pi-ask-user-0.17.2.json"), "utf8"));
const scratch = mkdtempSync(join(tmpdir(), "cypher-ask-user-"));
// The driver's frames bump; `until` waits for those, never for time.
const { bump, until } = progress();
const nthAsk = (out, n) => out.filter((f) => f.type === "policyAsk")[n];

// The fixture was recorded with no preference set anywhere: the same here.
for (const key of Object.keys(process.env)) if (key.startsWith("PI_ASK_USER_")) delete process.env[key];
process.env.PI_CODING_AGENT_DIR = join(scratch, "agent");
mkdirSync(process.env.PI_CODING_AGENT_DIR, { recursive: true });

/** What the Pi extension registers, through a stand-in for Pi's ExtensionAPI. */
function loadPi() {
  const tools = new Map();
  const handlers = new Map();
  cypherAskUser({
    registerTool: (definition) => tools.set(definition.name, definition),
    on: (event, handler) => handlers.set(event, [...(handlers.get(event) ?? []), handler]),
  });
  return { tools, handlers };
}

test("the fixture covers every scenario", () => {
  assert.deepEqual(
    fixture.runs.map((run) => run.name),
    SCENARIOS.map((scenario) => scenario.name),
  );
});

test("Pi: the registration is pi-ask-user's, byte for byte (model-facing fields, executionMode)", () => {
  const { tools, handlers } = loadPi();
  const registered = tools.get("ask_user");
  for (const key of Object.keys(fixture.registration)) {
    if (key === "parameters#json") continue;
    assert.deepEqual(registered[key], fixture.registration[key], key);
  }
  assert.equal(JSON.stringify(registered.parameters), fixture.registration["parameters#json"]);
  // pi-ask-user's own keys, less its terminal renderers.
  assert.deepEqual(
    Object.keys(registered).sort(),
    fixture.keys.filter((key) => key !== "renderCall" && key !== "renderResult").sort(),
  );
  // Its skill ships beside the extension.
  const [discover] = handlers.get("resources_discover");
  assert.deepEqual(discover(), { skillPaths: [join(SKILLS_DIR, "ask-user")] });
  assert.match(readFileSync(join(SKILLS_DIR, "ask-user", "SKILL.md"), "utf8"), /^---\nname: ask-user\n/);
});

for (const scenario of SCENARIOS) {
  test(`Pi: ${scenario.name}`, async () => {
    const registered = loadPi().tools.get("ask_user");
    const run = await runScenario(registered.execute.bind(registered), scenario);
    const expected = fixture.runs.find((entry) => entry.name === scenario.name);
    assert.deepEqual(run, expected);
  });
}

// ---- the Claude driver ----------------------------------------------------------------------

function fakeSdk() {
  const state = { tools: new Map(), closed: false };
  let wake;
  const query = ({ prompt }) => {
    (async () => {
      for await (const _ of prompt);
    })();
    return {
      async *[Symbol.asyncIterator]() {
        while (!state.closed) await new Promise((resolve) => (wake = resolve));
      },
      async interrupt() {},
      close() {
        state.closed = true;
        wake?.();
      },
    };
  };
  const chain = () => {
    const node = new Proxy(function () {}, { get: (_t, key) => (key === "then" ? undefined : () => node), apply: () => node });
    return node;
  };
  const sdk = {
    z: new Proxy({}, { get: () => () => chain() }),
    tool: (name, description, _shape, handler, extras) => {
      state.tools.set(name, { description, handler, extras });
      return { name };
    },
    createSdkMcpServer: (options) => ({ type: "sdk", name: options.name, instance: {} }),
  };
  return { state, query, sdk };
}

async function claudeDriver(agentDir = process.env.PI_CODING_AGENT_DIR) {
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
    tools: async () => [askUserTool()],
    permissions: () => ({ async syncLevel() {}, enforcing: false, floorOnly: false, config: { judge: {} }, useHost() {}, reload() {}, setTurn() {}, async stopProxy() {} }),
    pidFile: join(scratch, `pids-${Math.random()}.jsonl`),
    exit: () => {},
    agentDir,
  });
  await driver.handle({ type: "start", config: { cwd: scratch } });
  return { driver, sdk, out };
}

/** The question the Pi harness builds from one of Pi's dialogs (crates/harness/src/pi/session/ui.rs `bridge_ui_request`). */
function harnessQuestion(asked) {
  if (asked.method === "select") return { header: asked.title, question: asked.title, options: asked.options, multiSelect: false };
  const header = asked.title.includes("Selected option:") || asked.title.includes("Selected options:") ? "Optional comment" : "Your answer";
  return { header, question: asked.title, options: [], multiSelect: false };
}

test("Claude: the MCP tool is the same descriptor (name, description, schema, prompt notes)", async () => {
  const { driver, sdk } = await claudeDriver();
  const registered = sdk.state.tools.get("ask_user");
  assert.equal(registered.description, fixture.registration.description);
  // No readOnlyHint: Claude Code never runs it beside other calls (Pi's `executionMode: "sequential"`).
  assert.deepEqual(registered.extras, { annotations: { readOnlyHint: false } });
  const facing = modelFacing(askUserTool());
  assert.equal(JSON.stringify(facing.parameters), fixture.registration["parameters#json"]);
  assert.deepEqual(facing.promptGuidelines, fixture.registration.promptGuidelines);
  assert.equal(facing.promptSnippet, fixture.registration.promptSnippet);
  await driver.close();
});

for (const scenario of SCENARIOS.filter((entry) => entry.hasUI !== false)) {
  test(`Claude: ${scenario.name}`, async () => {
    const expected = fixture.runs.find((entry) => entry.name === scenario.name);
    const { driver, sdk, out } = await claudeDriver();
    const controller = new AbortController();
    if (scenario.aborted) controller.abort();
    const pending = sdk.state.tools.get("ask_user").handler(structuredClone(scenario.params), { _meta: { "claudecode/toolUseId": "toolu_1" }, signal: controller.signal });
    const asked = [];
    const answers = [...scenario.answers];
    for (const _ of expected.asked) {
      await until(() => nthAsk(out, asked.length), `stage ${asked.length + 1} is asked`);
      const frame = nthAsk(out, asked.length);
      assert.equal(frame.toolUseId, "toolu_1");
      const { id, ...question } = frame.questions[0];
      assert.equal(id, frame.requestId);
      asked.push(question);
      const label = answers.shift();
      await driver.handle({ type: "answer", requestId: frame.requestId, answers: label == null ? [] : [{ questionId: frame.requestId, labels: [label] }] });
    }
    const result = await pending;
    assert.deepEqual(asked, expected.asked.map(harnessQuestion));
    assert.equal(out.filter((f) => f.type === "policyAsk").length, expected.asked.length, "no further question");
    if (expected.error !== undefined) assert.deepEqual(result, { content: [{ type: "text", text: expected.error }], isError: true });
    else assert.deepEqual(result, { content: expected.result.content });
    await driver.close();
  });
}

test("Claude: a withdrawn question (the turn stopped) cancels, and the clients' question goes", async () => {
  const { driver, sdk, out } = await claudeDriver();
  const controller = new AbortController();
  const pending = sdk.state.tools.get("ask_user").handler({ question: "Ship?", options: ["yes"] }, { _meta: { "claudecode/toolUseId": "toolu_2" }, signal: controller.signal });
  await until(() => nthAsk(out, 0), "the question");
  const ask = nthAsk(out, 0);
  assert.deepEqual(ask.questions[0].options, ["yes", FREEFORM_SENTINEL]);
  controller.abort();
  assert.deepEqual(await pending, { content: [{ type: "text", text: "User cancelled the question" }] });
  assert.ok(out.some((f) => f.type === "askWithdrawn" && f.requestId === ask.requestId));
  await driver.close();
});

test("allowComment: the call's, then PI_ASK_USER_ALLOW_COMMENT, then ask-user.json, then off; a broken file says where", () => {
  const dir = join(scratch, "prefs");
  mkdirSync(dir, { recursive: true });
  assert.equal(allowCommentPreference(undefined, {}, dir), false);
  writeFileSync(join(dir, "ask-user.json"), JSON.stringify({ allowComment: true }));
  assert.equal(allowCommentPreference(undefined, {}, dir), true);
  assert.equal(allowCommentPreference(undefined, { PI_ASK_USER_ALLOW_COMMENT: "off" }, dir), false);
  assert.equal(allowCommentPreference(undefined, { PI_ASK_USER_ALLOW_COMMENT: "maybe" }, dir), true);
  assert.equal(allowCommentPreference(false, { PI_ASK_USER_ALLOW_COMMENT: "on" }, dir), false);
  assert.equal(allowCommentPreference(undefined, { PI_CODING_AGENT_DIR: dir }), true);
  writeFileSync(join(dir, "ask-user.json"), "{");
  assert.throws(() => allowCommentPreference(undefined, {}, dir), /Failed to parse ask-user settings at .*ask-user\.json/);
});

test("Claude: the owner's ask-user.json turns the comment stage on, as on Pi", async () => {
  const agentDir = join(scratch, "agent-comment");
  mkdirSync(agentDir, { recursive: true });
  writeFileSync(join(agentDir, "ask-user.json"), JSON.stringify({ allowComment: true }));
  const { driver, sdk, out } = await claudeDriver(agentDir);
  const pending = sdk.state.tools.get("ask_user").handler({ question: "Ship?", options: ["yes"] }, { _meta: { "claudecode/toolUseId": "toolu_3" }, signal: new AbortController().signal });
  for (const [seen, label] of ["yes", "soon"].entries()) {
    await until(() => nthAsk(out, seen), `stage ${seen + 1}`);
    const frame = nthAsk(out, seen);
    await driver.handle({ type: "answer", requestId: frame.requestId, answers: [{ questionId: frame.requestId, labels: [label] }] });
  }
  assert.deepEqual(await pending, { content: [{ type: "text", text: "User answered: yes — soon" }] });
  await driver.close();
});

test("ask-user-options-v1: the runtime's freeform sentinel is the one every client and the engine recognise", () => {
  const vectors = JSON.parse(readFileSync(join(here, "..", "..", "protocol", "vectors", "ask-user-options-v1.json"), "utf8"));
  assert.equal(FREEFORM_SENTINEL, vectors.sentinel);
});
