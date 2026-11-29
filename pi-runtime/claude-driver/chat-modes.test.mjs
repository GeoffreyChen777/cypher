// Cypher's prompt blocks and per-chat modes on a Claude chat (docs/design/commands.md §1.2, step 5),
// through the driver against a fake query(): the exact `systemPrompt.append` (order, bytes, the
// same on a resume), `/explain` and `/scripts` answered as Pi answers them and told the model by a
// note ahead of its next message, and Cypher's `codemode` tool, whose nested calls take the
// direct calls' permission path (an owner question under the script's call). The sandbox here is
// a stand-in; driver.staged.test.mjs runs the real @earendil-works/pi-codemode.
import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

import { Driver, transcriptDir } from "./driver.ts";
import { chatModes, EXPLAIN_GIVEN_ENTRY, SCRIPTS_GIVEN_ENTRY } from "./chat-modes.ts";
import { stagedSidecarName } from "./claude-host.ts";
import { withoutCodemodeHeader } from "./mapper.ts";
import { claudeAppend, FILE_REFERENCES, projectContext } from "../features/prompt-blocks.ts";
import { codemodeTool, SCRIPTS_OFF_TEXT } from "../tools/codemode.ts";

const here = dirname(fileURLToPath(import.meta.url));
const app = join(here, "..", "..", "crates", "harness", "src", "pi");
const rendering = await import(pathToFileURL(join(app, "chat-rendering.ts")).href);
const explain = await import(pathToFileURL(join(app, "explain.ts")).href);

const tick = () => new Promise((resolve) => setImmediate(resolve));
const settle = async () => {
  for (let i = 0; i < 20; i++) await tick();
};
const scratch = mkdtempSync(join(tmpdir(), "cypher-claude-chat-modes-test-"));
// Sidecars go beside CC's transcripts: under the test's own config dir, never ~/.claude.
const claudeDir = join(scratch, "claude");

function fakeZ() {
  const chain = () => {
    const node = new Proxy(function () {}, { get: (_target, key) => (key === "then" ? undefined : () => node), apply: () => node });
    return node;
  };
  return new Proxy({}, { get: () => () => chain() });
}

function fakeSdk() {
  const state = { options: undefined, pushed: [], closed: false, feed: undefined, tools: new Map() };
  const queue = [];
  let wake;
  state.feed = (...messages) => {
    queue.push(...messages);
    wake?.();
  };
  const query = ({ prompt, options }) => {
    state.options = options;
    (async () => {
      for await (const message of prompt) state.pushed.push(message);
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
  const sdk = {
    z: fakeZ(),
    tool: (name, description, shape, handler, extras) => {
      state.tools.set(name, { name, description, handler, extras });
      return { name };
    },
    createSdkMcpServer: (options) => ({ type: "sdk", name: options.name, instance: {} }),
  };
  return { state, query, sdk };
}

function fakePermissions() {
  return {
    async syncLevel() {},
    enforcing: true,
    floorOnly: false,
    config: { tools: { overrides: {}, mcp: "elevate" }, judge: {} },
    async gateTool() {
      return undefined;
    },
    async requestToolUse(name, input, host) {
      const answer = await host.ui.select(`Allow ${name}?\n\nCommand: ${input.command}\ncypher-permission: {"kind":"exec","toolCallId":"${host.toolCallId}"}`, ["Allow once", "Deny"]);
      return answer === "Allow once" ? { ok: true } : { ok: false, reason: `Permission denied: the user denied ${name}.` };
    },
    useHost() {},
    reload() {},
    setTurn() {},
    async stopProxy() {},
  };
}

/** A stand-in for pi-codemode: the script as an async function, with `tools`, `text`, `console`, `store`/`load`. */
const fakeCodemode = {
  CodemodeSandbox: class {
    constructor(options) {
      this.options = options;
    }
    async execute(code, { signal, store }) {
      const output = [];
      const writes = { set: {}, delete: [] };
      const tools = Object.fromEntries(this.options.tools.map((tool) => [tool.name, (args) => tool.execute(args, { signal })]));
      const text = (value) => output.push({ type: "text", text: typeof value === "string" ? value : JSON.stringify(value) });
      const log = { log: (...args) => output.push({ type: "text", text: args.join(" "), console: true }) };
      const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
      try {
        const value = await new AsyncFunction("tools", "text", "console", "store", "load", code)(tools, text, log, (key, value) => (writes.set[key] = value), (key) => store[key]);
        return { ok: true, value, output, calls: [], storeWrites: writes };
      } catch (error) {
        return { ok: false, error: { kind: "script", name: error.name, message: error.message, stack: `${error.name}: ${error.message}` }, output, calls: [] };
      }
    }
    async close() {}
  },
  parseCodemodeSource: (input) => ({ code: input, options: {} }),
  renderToolSample: (tool) => `declare function ${tool.name}(args: object): ${tool.outputSchema?.type ?? "unknown"};`,
  toCodemodeIdentifier: (name) => name.replace(/[^A-Za-z0-9_$]/g, "_"),
};

/** A `bash` whose handler asks the owner, as the checked tool's `guarded` does through the chat. */
const askingBash = {
  name: "bash",
  label: "bash",
  description: "Run a command",
  parameters: { type: "object", properties: { command: { type: "string" } }, required: ["command"] },
  promptSnippet: "Run shell commands",
  async handler(args, { signal, toolUseId, chat }) {
    const outcome = await chat.permissions().requestToolUse("bash", args, chat.request(signal, toolUseId));
    if (!outcome.ok) return { content: [{ type: "text", text: outcome.reason }], isError: true };
    return { content: [{ type: "text", text: `ran ${args.command}` }] };
  },
};
const echo = {
  name: "echo",
  label: "echo",
  description: "Echo",
  parameters: { type: "object", properties: { say: { type: "string" } }, required: ["say"] },
  async handler(args) {
    return { content: [{ type: "text", text: `echo ${args.say}` }] };
  },
};
const askUser = { name: "ask_user", label: "ask_user", description: "Ask", exposure: "model-only", parameters: { type: "object", properties: {} }, async handler() {} };

function harness({ contextFiles, modules = { chatRendering: rendering.CHAT_RENDERING, explain }, ...overrides } = {}) {
  const sdk = fakeSdk();
  const out = [];
  let n = 0;
  const modes = chatModes({ modules, contextFiles: contextFiles ?? (() => []) });
  const driver = new Driver({
    query: sdk.query,
    sdk: sdk.sdk,
    write: (frame) => out.push(JSON.parse(JSON.stringify(frame))),
    versions: { sdk: "0.3.321", cli: "2.1.321" },
    tools: async () => [askingBash, echo, askUser],
    permissions: () => fakePermissions(),
    mint: () => `m${++n}`,
    pidFile: join(scratch, `pids-${Math.random()}.jsonl`),
    exit: () => {},
    modes,
    note: (self) => modes.note(self),
    codemode: fakeCodemode,
    ...overrides,
  });
  const events = (type) => out.filter((frame) => frame.type === "event" && (!type || frame.event.type === type)).map((frame) => frame.event);
  return { driver, sdk, out, events, modes };
}

const init = (session = "sess-modes") => ({ type: "system", subtype: "init", session_id: session, model: "claude-haiku-5-5", cwd: scratch, tools: ["Read", "Glob", "mcp__cypher__bash", "mcp__cypher__echo", "mcp__cypher__ask_user", "mcp__cypher__codemode"], slash_commands: ["compact"] });
const result = (uuid, session = "sess-modes") => ({ type: "result", subtype: "success", is_error: false, result: "ok", session_id: session, user_message_uuids: [uuid] });
const textOf = (message) => (typeof message.message.content === "string" ? message.message.content : message.message.content.map((part) => part.text).join("\n\n"));

test("the appended prompt: Pi's blocks in Pi's order, byte for byte, the same when the chat resumes", async () => {
  const files = [
    { path: "/agent/AGENTS.md", content: "Agent-wide rule." },
    { path: `${scratch}/AGENTS.md`, content: "Project rule." },
  ];
  const first = harness({ contextFiles: () => files });
  await first.driver.handle({ type: "start", config: { cwd: scratch, configDir: claudeDir, appendSystemPrompt: "OWNER TEXT\n\nMEMORY" } });
  const append = first.sdk.state.options.systemPrompt.append;
  const notes = "Notes on Cypher's tools:\n- mcp__cypher__bash: Run shell commands\n- mcp__cypher__codemode: Run JavaScript that calls other tools\n  - Use codemode to batch independent tool calls (Promise.allSettled), chain them, or filter large output, instead of many separate calls.";
  const context = `<project_context>\nProject-specific instructions and guidelines:\n\n<project_instructions path="/agent/AGENTS.md">\nAgent-wide rule.\n</project_instructions>\n\n<project_instructions path="${scratch}/AGENTS.md">\nProject rule.\n</project_instructions>\n</project_context>`;
  assert.equal(append, [FILE_REFERENCES, rendering.CHAT_RENDERING, "OWNER TEXT\n\nMEMORY", notes, context].join("\n\n"));
  assert.equal(projectContext(files), context);
  // Explainer on (the sidecar's last state): its block after the rest of the addendum, before the context.
  const dir = transcriptDir(scratch, claudeDir);
  first.sdk.state.feed(init());
  await first.driver.handle({ type: "send", uuid: "u-1", text: "hi" });
  await settle();
  first.driver.chatHost.appendEntry(explain.STATE_ENTRY_TYPE, { version: 1, enabled: true, focus: "the parser" });
  first.driver.close();
  const again = () => harness({ contextFiles: () => files });
  const second = again();
  await second.driver.handle({ type: "start", config: { cwd: scratch, configDir: claudeDir, resume: "sess-modes", appendSystemPrompt: "OWNER TEXT\n\nMEMORY" } });
  const resumed = second.sdk.state.options.systemPrompt.append;
  assert.equal(resumed, [FILE_REFERENCES, rendering.CHAT_RENDERING, "OWNER TEXT\n\nMEMORY", notes, explain.trackingBlock("the parser"), context].join("\n\n"));
  second.driver.close();
  const third = again();
  await third.driver.handle({ type: "start", config: { cwd: scratch, configDir: claudeDir, resume: "sess-modes", appendSystemPrompt: "OWNER TEXT\n\nMEMORY" } });
  assert.equal(third.sdk.state.options.systemPrompt.append, resumed, "byte-stable across resumes");
  third.driver.close();
  assert.ok(readFileSync(join(dir, "sess-modes.cypher.jsonl"), "utf8").includes(explain.STATE_ENTRY_TYPE));
});

test("an engine that names no app files: the file references and the rest, no chat-rendering block", async () => {
  const { driver, sdk } = harness({ modules: {} });
  await driver.handle({ type: "start", config: { cwd: scratch, configDir: claudeDir, appendSystemPrompt: "PROFILE" } });
  assert.ok(sdk.state.options.systemPrompt.append.startsWith(`${FILE_REFERENCES}\n\nPROFILE\n\n`));
  assert.ok(!sdk.state.options.systemPrompt.append.includes("<cypher_rendering>"));
  // `/explain` without the app's file says so rather than reaching Claude Code.
  await driver.handle({ type: "send", uuid: "e", text: "/explain" });
  await settle();
  assert.equal(sdk.state.pushed.length, 0);
  driver.close();
  assert.equal(claudeAppend({}), FILE_REFERENCES);
});

test("/explain on a Claude chat: the page now (Pi's first prompt), the tracking block by note ahead of it; status; off told once", async () => {
  const { driver, sdk, events } = harness();
  const session = "sess-explain";
  await driver.handle({ type: "start", config: { cwd: scratch, configDir: claudeDir } });
  sdk.state.feed(init(session));
  await driver.handle({ type: "send", uuid: "u-0", text: "build it" });
  await settle();
  assert.equal(textOf(sdk.state.pushed[0]), "build it", "nothing to tell at first");
  sdk.state.feed(result("u-0", session));
  await settle();
  await driver.handle({ type: "send", uuid: "u-1", text: "/explain the parser" });
  await settle();
  const pushed = sdk.state.pushed[1];
  assert.equal(pushed.uuid, "u-1");
  assert.deepEqual(
    pushed.message.content.map((part) => part.text),
    [
      `<system-reminder>\nThe owner turned on the live session explainer for this chat (/explain). Follow the instructions below from now on.\n\n${explain.trackingBlock("the parser")}\n</system-reminder>`,
      explain.firstPrompt("the parser"),
    ],
  );
  sdk.state.feed(result("u-1", session));
  await settle();
  await driver.handle({ type: "send", uuid: "u-2", text: "/explain status" });
  await settle();
  assert.equal(events("done").at(-1).result, "The session explainer is on, focused on: the parser.");
  await driver.handle({ type: "send", uuid: "u-3", text: "/explain off" });
  await settle();
  assert.equal(events("done").at(-1).result, explain.STOPPED_TEXT);
  await driver.handle({ type: "send", uuid: "u-4", text: "next" });
  await settle();
  const off = sdk.state.pushed.at(-1).message.content.map((part) => part.text);
  assert.match(off[0], /turned the live session explainer off.*"Session explainer" artifact/s);
  assert.equal(off[1], "next");
  sdk.state.feed(result("u-4", session));
  await settle();
  await driver.handle({ type: "send", uuid: "u-5", text: "and on" });
  await settle();
  assert.equal(textOf(sdk.state.pushed.at(-1)), "and on", "told once");
  // The sidecar holds Pi's state entries and what the model was told.
  const sidecar = readFileSync(join(transcriptDir(scratch, claudeDir), `${session}.cypher.jsonl`), "utf8").trim().split("\n").map((line) => JSON.parse(line));
  assert.deepEqual(sidecar.filter((entry) => entry.type === explain.STATE_ENTRY_TYPE).map((entry) => entry.data), [
    { version: 1, enabled: true, focus: "the parser" },
    { version: 1, enabled: false, focus: "the parser" },
  ]);
  assert.deepEqual(sidecar.filter((entry) => entry.type === EXPLAIN_GIVEN_ENTRY).at(-1).data, { enabled: false });
  driver.close();
});

test("/scripts on a Claude chat: Pi's replies, a call refused while off, the model told once each way", async () => {
  const { driver, sdk, events } = harness();
  const session = "sess-scripts";
  await driver.handle({ type: "start", config: { cwd: scratch, configDir: claudeDir } });
  sdk.state.feed(init(session));
  const codemode = sdk.state.tools.get("codemode");
  assert.ok(codemode, "the codemode tool is offered");
  assert.match(codemode.description, /^Run JavaScript that calls other tools\./);
  assert.match(codemode.description, /### `bash`\ndeclare function bash/);
  assert.match(codemode.description, /### `echo`/);
  assert.doesNotMatch(codemode.description, /ask_user/, "model-only tools stay out of scripts");
  await driver.handle({ type: "send", uuid: "s-1", text: "/scripts off" });
  await settle();
  assert.equal(events("done").at(-1).result, "Scripts off.");
  const refused = await codemode.handler({ code: "return 1" }, { _meta: { "claudecode/toolUseId": "toolu_s" } });
  assert.deepEqual(refused, { content: [{ type: "text", text: SCRIPTS_OFF_TEXT }], isError: true });
  await driver.handle({ type: "send", uuid: "s-2", text: "go" });
  await settle();
  assert.match(sdk.state.pushed.at(-1).message.content[0].text, /turned scripts off.*don't call mcp__cypher__codemode/s);
  sdk.state.feed(result("s-2", session));
  await settle();
  await driver.handle({ type: "send", uuid: "s-3", text: "/scripts" });
  await settle();
  assert.equal(events("done").at(-1).result, "Scripts on.");
  await driver.handle({ type: "send", uuid: "s-4", text: "again" });
  await settle();
  assert.match(sdk.state.pushed.at(-1).message.content[0].text, /turned scripts back on/);
  const ran = await codemode.handler({ code: "return 1" }, { _meta: { "claudecode/toolUseId": "toolu_t" } });
  assert.equal(ran.isError, undefined);
  const sidecar = readFileSync(join(transcriptDir(scratch, claudeDir), `${session}.cypher.jsonl`), "utf8").trim().split("\n").map((line) => JSON.parse(line));
  assert.deepEqual(sidecar.filter((entry) => entry.type === "cypher-codemode.state").map((entry) => entry.data), [{ version: 1, enabled: false }, { version: 1, enabled: true }]);
  assert.deepEqual(sidecar.filter((entry) => entry.type === SCRIPTS_GIVEN_ENTRY).map((entry) => entry.data.enabled), [false, true], "the first message tells it off, the next on");
  driver.close();
});

test("/scripts off before the chat's first prompt: kept in its staged sidecar (the engine's / menu reads it, the next driver gets it back), moved into the session's sidecar at init", async () => {
  const chatId = "chat-staged-1";
  const dir = transcriptDir(scratch, claudeDir);
  assert.equal(stagedSidecarName(chatId), `cypher-chat-${chatId}.cypher.jsonl`, "Rust's transcript::staged_sidecar_file names the same file");
  assert.equal(stagedSidecarName("../x"), undefined, "a chat id that is not one file name stages nothing");
  const staged = join(dir, stagedSidecarName(chatId));
  const first = harness({ chatId });
  await first.driver.handle({ type: "start", config: { cwd: scratch, configDir: claudeDir } });
  await first.driver.handle({ type: "send", uuid: "p-1", text: "/scripts off" });
  await settle();
  assert.equal(first.events("done").at(-1).result, "Scripts off.");
  const lines = () => readFileSync(staged, "utf8").trim().split("\n").map((line) => JSON.parse(line));
  assert.deepEqual(lines().map((entry) => [entry.type, entry.data]), [["cypher-codemode.state", { version: 1, enabled: false }]]);
  first.driver.close();
  // The engine restarted the driver before any prompt: the switch is still off.
  const { driver, sdk, modes } = harness({ chatId });
  await driver.handle({ type: "start", config: { cwd: scratch, configDir: claudeDir } });
  assert.equal(modes.scriptsEnabled(driver), false);
  sdk.state.feed(init("sess-staged"));
  await driver.handle({ type: "send", uuid: "p-2", text: "go" });
  await settle();
  assert.match(sdk.state.pushed.at(-1).message.content[0].text, /turned scripts off/);
  assert.equal(existsSync(staged), false, "moved into the session's sidecar");
  const sidecar = readFileSync(join(dir, "sess-staged.cypher.jsonl"), "utf8").trim().split("\n").map((line) => JSON.parse(line));
  assert.deepEqual(sidecar.filter((entry) => entry.type === "cypher-codemode.state").map((entry) => entry.data), [{ version: 1, enabled: false }]);
  // A resumed chat never stages.
  const resumed = harness({ chatId: "chat-staged-2" });
  await resumed.driver.handle({ type: "start", config: { cwd: scratch, configDir: claudeDir, resume: "sess-staged" } });
  await resumed.driver.handle({ type: "send", uuid: "p-3", text: "/scripts on" });
  await settle();
  assert.equal(existsSync(join(dir, stagedSidecarName("chat-staged-2"))), false);
  driver.close();
  resumed.driver.close();
});

test("codemode: a nested bash that needs approval asks the owner under the script's call; the script goes on with its answer", async () => {
  const { driver, sdk, out } = harness();
  await driver.handle({ type: "start", config: { cwd: scratch, configDir: claudeDir } });
  const codemode = sdk.state.tools.get("codemode");
  const running = codemode.handler(
    { code: 'const a = await tools.echo({ say: "x" });\nconst b = await tools.bash({ command: "git push" });\ntext(a);\nconsole.log("done");\nstore("n", 1);\nreturn b;' },
    { _meta: { "claudecode/toolUseId": "toolu_script" }, signal: new AbortController().signal },
  );
  await settle();
  const ask = out.find((frame) => frame.type === "policyAsk");
  assert.equal(ask.toolUseId, "toolu_script", "asked under the script's call");
  assert.equal(ask.questions[0].header, "Allow bash?");
  assert.deepEqual(ask.questions[0].permission, { kind: "exec", toolCallId: "toolu_script" });
  await driver.handle({ type: "answer", requestId: ask.requestId, answers: [{ labels: ["Allow once"] }] });
  const reply = await running;
  assert.equal(reply.content.length, 2, "Pi's two parts: the status block, then the output");
  assert.match(reply.content.map((part) => part.text).join(""), /^Script completed\nWall time \d+\.\d seconds\nOutput:\n==> text 1\/2 <==\necho x\n==> text 2\/2 <==\nran git push\n<console_output>\ndone\n<\/console_output>$/);
  assert.equal(reply.isError, undefined);
  // The store's write is the chat's entry; the next script loads it.
  assert.deepEqual(driver.chatHost.transcript().filter((entry) => entry.customType === "codemode-store").map((entry) => entry.data), [{ set: { n: 1 }, delete: [] }]);
  const loaded = await codemode.handler({ code: 'return load("n") + 1' }, { _meta: { "claudecode/toolUseId": "toolu_load" } });
  assert.equal(loaded.content[1].text, "2");
  // The owner's Deny fails the nested call; the script's error says what ran.
  const denied = codemode.handler({ code: 'await tools.bash({ command: "rm -rf x" });' }, { _meta: { "claudecode/toolUseId": "toolu_rm" } });
  await settle();
  const second = out.filter((frame) => frame.type === "policyAsk").at(-1);
  await driver.handle({ type: "answer", requestId: second.requestId, answers: [{ labels: ["Deny"] }] });
  const failed = await denied;
  assert.equal(failed.isError, true);
  assert.match(failed.content[0].text, /^Script failed\n/);
  assert.match(failed.content.at(-1).text, /^Script error:\nError: Permission denied: the user denied bash\.\n\nTool calls made before the failure \(they are not undone\): bash \(error\)$/);
  // A nested call takes the direct call's PreToolUse decision first: a refusal there never reaches the handler.
  driver.policy.decide = async (name) => ({ ok: false, reason: `Permission denied: ${name} is off.` });
  const blocked = await codemode.handler({ code: 'return await tools.echo({ say: "y" })' }, { _meta: { "claudecode/toolUseId": "toolu_e" } });
  assert.match(blocked.content.at(-1).text, /Permission denied: mcp__cypher__echo is off\./);
  driver.close();
});

test("a child whose profile leaves codemode out has no scripts; the codemode result's status block stays out of the transcript", async () => {
  const { driver, sdk, events } = harness();
  await driver.handle({ type: "start", config: { cwd: scratch, configDir: claudeDir, tools: ["Read", "mcp__cypher__bash"] } });
  assert.deepEqual([...sdk.state.tools.keys()], ["bash"]);
  await driver.handle({ type: "send", uuid: "c-1", text: "/scripts on" });
  await settle();
  assert.equal(events("error").at(-1), undefined);
  assert.equal(events("done").at(-1).result, "Scripts are not available in this chat.");
  driver.close();
  // The mapper drops the header as the Pi harness does.
  const content = [{ type: "text", text: "Script completed\nWall time 0.1 seconds\nOutput:\n" }, { type: "text", text: "version 1" }];
  assert.deepEqual(withoutCodemodeHeader(content), [content[1]]);
  const own = [{ type: "text", text: "Script completed\nall good" }];
  assert.equal(withoutCodemodeHeader(own), own);
  const second = harness();
  await second.driver.handle({ type: "start", config: { cwd: scratch, configDir: claudeDir } });
  await second.driver.handle({ type: "send", uuid: "c-2", text: "x" });
  second.sdk.state.feed(
    init("sess-child"),
    { type: "assistant", message: { id: "a1", content: [{ type: "tool_use", id: "toolu_cm", name: "mcp__cypher__codemode", input: { code: "return 1" } }] }, parent_tool_use_id: null },
    { type: "user", message: { content: [{ type: "tool_result", tool_use_id: "toolu_cm", content }] }, parent_tool_use_id: null },
  );
  await settle();
  assert.deepEqual(second.events("toolCall").at(-1), { type: "toolCall", id: "toolu_cm", call: { kind: "unknown", name: "codemode", input: { code: "return 1" } } });
  assert.deepEqual(second.events("toolResult").at(-1), { type: "toolResult", id: "toolu_cm", isError: false, output: "version 1" });
  second.driver.close();
  // The tool alone: Pi's fields, Claude only, the description lists exactly the callable tools.
  const tool = codemodeTool(fakeCodemode, { callable: () => [echo], enabled: () => true, check: async () => undefined, entries: () => [], appendEntry() {} });
  assert.deepEqual(tool.runtimes, ["claude"]);
  assert.equal(tool.exposure, "model-only");
  assert.deepEqual(tool.parameters, { type: "object", properties: { code: { type: "string", description: "Raw JavaScript source." } }, required: ["code"] });
  assert.match(tool.description, /Nested tools:\n\n### `echo`\ndeclare function echo\(args: object\): string;$/);
});

test("the host lists /explain and /scripts with the descriptions Pi registers them with (the vector's nativeCommands)", async () => {
  const vectors = JSON.parse(readFileSync(new URL("../../protocol/vectors/chat-controls-v1.json", import.meta.url), "utf8"));
  const registered = new Map();
  const pi = { registerCommand: (name, options) => registered.set(name, options.description), on() {}, appendEntry() {}, sendUserMessage() {}, getActiveTools: () => [], getAllTools: () => [], setActiveTools() {} };
  explain.default(pi);
  (await import("../extensions/cypher-codemode.ts")).default(pi);
  const rows = vectors.nativeCommands.filter((row) => ["explain", "scripts"].includes(row.name));
  assert.deepEqual(rows, [
    { name: "explain", description: registered.get("explain") },
    { name: "scripts", description: registered.get("scripts") },
  ]);
});
