// Translation and Fast mode on a Claude chat (docs/design/runtimes.md §7.1), through the driver
// against a fake query(): what the driver gives Claude Code (the translated prompt, the fast-mode
// settings and applyFlagSettings calls), what it writes (the side-band AgentEvents, before the
// turn's Done; the notices), the claude-bridge route of the translation model (a one-off
// query()), and the frames' AgentEvent form against protocol/vectors/agent-events-v1.json
// `sideBand` (the Rust half: crates/harness/src/claude/tests.rs).
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { Driver } from "./driver.ts";
import { sdkStream, translationModels } from "./models.ts";
import { ChatTranslation, statusEvent, TRANSLATION_STATUS_MAX_BYTES } from "./translation.ts";
import { reasonText } from "./fast-mode.ts";
import { translationPayload } from "../features/translation.ts";

// The offline language detector is the engine's: never a real engine's socket from a test
// (a live connection would also keep the process alive). Undetected text always translates.
delete process.env.CYPHER_ENGINE_CLIENT_MODULE;
delete process.env.CYPHER_ENGINE_SOCKET;
const here = dirname(fileURLToPath(import.meta.url));
const wire = JSON.parse(readFileSync(join(here, "..", "..", "protocol", "vectors", "agent-events-v1.json"), "utf8"));
const tick = () => new Promise((resolve) => setImmediate(resolve));
const settle = async () => {
  for (let i = 0; i < 20; i++) await tick();
};
const scratch = mkdtempSync(join(tmpdir(), "cypher-claude-modes-test-"));

function fakeZ() {
  const chain = () => {
    const node = new Proxy(function () {}, { get: (_target, key) => (key === "then" ? undefined : () => node), apply: () => node });
    return node;
  };
  return new Proxy({}, { get: () => () => chain() });
}

/** A fake Agent SDK query: records what the driver pushes and sets, yields what the test feeds. */
function fakeSdk({ fastModels = { "claude-opus-5-5": true, "claude-haiku-5-5": false } } = {}) {
  const state = { options: undefined, pushed: [], flags: [], closed: false, feed: undefined, tools: new Map() };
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
      async applyFlagSettings(settings) {
        state.flags.push(settings);
      },
      async supportedModels() {
        return Object.entries(fastModels).map(([value, supportsFastMode]) => ({ value, ...(supportsFastMode ? { supportsFastMode } : {}) }));
      },
    };
  };
  const sdk = {
    z: fakeZ(),
    tool: (name, _description, _shape, handler) => {
      state.tools.set(name, handler);
      return { name };
    },
    createSdkMcpServer: (options) => ({ type: "sdk", name: options.name, instance: {} }),
  };
  return { state, query, sdk };
}

function fakePermissions() {
  return { async syncLevel() {}, enforcing: false, floorOnly: false, config: { tools: { overrides: {}, mcp: "elevate" }, judge: {} }, async gateTool() {}, useHost() {}, reload() {}, setTurn() {}, async stopProxy() {} };
}

/** A translation model that answers from `dictionary` (Pi's registry route). */
function fakeRegistry(dictionary, requested) {
  return {
    find: (provider, id) => (provider === "p" ? { provider, id, api: "openai-completions", reasoning: false } : undefined),
    stream: (_model, { messages }) => {
      const source = translationPayload(messages[0].content);
      let text;
      if (source.startsWith("[")) {
        // An ask_user call's texts, translated together.
        const texts = JSON.parse(source);
        requested.push(...texts);
        text = JSON.stringify(texts.map((t) => dictionary[t] ?? t));
      } else {
        requested.push(source);
        text = dictionary[source] ?? source;
      }
      return {
        async *[Symbol.asyncIterator]() {
          // Two partials, as a streaming provider sends them.
          yield { type: "text_delta", partial: { content: [{ type: "text", text: text.slice(0, 2) }] } };
          yield { type: "text_delta", partial: { content: [{ type: "text", text }] } };
        },
        result: async () => ({ stopReason: "stop", content: [{ type: "text", text }] }),
      };
    },
  };
}

function agentDir(translation, settings) {
  const dir = mkdtempSync(join(scratch, "agent-"));
  if (translation) writeFileSync(join(dir, "translation.json"), JSON.stringify(translation));
  if (settings) writeFileSync(join(dir, "settings.json"), JSON.stringify(settings));
  return dir;
}

function harness({ dictionary = {}, translation, settings, sdkOptions, tools = [] } = {}) {
  const sdk = fakeSdk(sdkOptions);
  const out = [];
  const requested = [];
  const dir = agentDir(translation, settings);
  process.env.PI_CODING_AGENT_DIR = dir;
  let n = 0;
  const driver = new Driver({
    query: sdk.query,
    sdk: sdk.sdk,
    write: (frame) => out.push(JSON.parse(JSON.stringify(frame))),
    versions: { sdk: "0.3.321", cli: "2.1.321" },
    tools: async () => tools,
    permissions: () => fakePermissions(),
    mint: () => `m${++n}`,
    pidFile: join(scratch, `pids-${Math.random()}.jsonl`),
    exit: () => {},
    interruptFallbackMs: 50,
    agentDir: dir,
    translation: (self) =>
      new ChatTranslation({
        model: () => self.config?.model ?? undefined,
        sessionId: () => self.mapper?.sessionId ?? undefined,
        event: (event) => out.push({ type: "event", event: JSON.parse(JSON.stringify(event)) }),
        appendEntry: (type, data) => self.chatHost.appendEntry(type, data),
        models: translationModels({ query: () => assert.fail("no SDK call"), registry: () => fakeRegistry(dictionary, requested) }),
      }),
  });
  const events = (type) => out.filter((frame) => frame.type === "event" && (!type || frame.event.type === type)).map((frame) => frame.event);
  return { driver, sdk, out, events, requested, dir };
}

const init = (extra = {}) => ({ type: "system", subtype: "init", session_id: "sess-1", model: "claude-haiku-5-5", cwd: "/w", tools: ["Read", "Glob", "WebSearch", "WebFetch", "TodoWrite", "Artifact"], slash_commands: [], ...extra });
const result = (extra = {}) => ({ type: "result", subtype: "success", is_error: false, result: "ok", session_id: "sess-1", ...extra });
const assistant = (id, content) => ({ type: "assistant", parent_tool_use_id: null, message: { id, model: "claude-haiku-5-5", content } });
const TRANSLATING = {
  sourceLanguage: "Chinese",
  targetLanguage: "English",
  translationModel: "p/translator",
  enabledModels: ["claude-bridge/claude-haiku-5-5"],
  translateUserMessages: true,
  translateFinalResponses: true,
  translateIntermediateResponses: true,
};

test("a prompt reaches Claude Code translated, under Cypher's uuid, with its pair reported and recorded", async () => {
  const { driver, sdk, events, requested } = harness({ dictionary: { 发布新版本: "Release a new version" }, translation: TRANSLATING });
  await driver.handle({ type: "start", config: { cwd: "/w", configDir: join(scratch, "cc"), model: "claude-haiku-5-5" } });
  await driver.handle({ type: "send", uuid: "u-1", text: "发布新版本" });
  await settle();
  assert.deepEqual(requested, ["发布新版本"]);
  assert.equal(sdk.state.pushed.length, 1);
  assert.equal(sdk.state.pushed[0].uuid, "u-1");
  assert.equal(sdk.state.pushed[0].message.content, "Release a new version");
  assert.deepEqual(events("inputTranslation"), [{ type: "inputTranslation", source: "发布新版本", text: "Release a new version" }]);
  // The fork helper's record goes to the chat's sidecar (Pi: a session entry).
  assert.deepEqual(
    driver.chatHost.transcript().filter((entry) => entry.customType === "cypher-translation-input").map((entry) => entry.data),
    [{ original: "发布新版本", translated: "Release a new version" }],
  );
  // The judge reads what the agent read, as on Pi (the session keeps the translation).
  assert.equal(driver.conversation.at(-1).message.content, "Release a new version");
  driver.close();
});

test("a final answer's frames stream, and the turn's Done waits for its last frame", async () => {
  const { driver, sdk, out, requested } = harness({ dictionary: { "All done.": "全部完成。" }, translation: { ...TRANSLATING, sourceLanguage: "Chinese" } });
  await driver.handle({ type: "start", config: { cwd: "/w", configDir: join(scratch, "cc"), model: "claude-haiku-5-5" } });
  await driver.handle({ type: "send", uuid: "u-1", text: "ok" });
  await settle();
  sdk.state.feed(init(), assistant("msg-1", [{ type: "text", text: "All done." }]), result({ result: "All done." }));
  await settle();
  assert.deepEqual(requested.slice(-1), ["All done."]);
  const kinds = out.filter((f) => f.type === "event").map((f) => f.event.type);
  const done = kinds.lastIndexOf("done");
  const frames = out.filter((f) => f.type === "event" && f.event.type === "translation").map((f) => f.event);
  assert.ok(frames.length >= 2, "an opening frame, then the translation");
  assert.deepEqual(frames[0], { type: "translation", text: "All done." }, "the opening frame re-states the answer");
  assert.deepEqual(frames.at(-1), { type: "translation", text: "All done.\n\n---\n\n全部完成。" });
  assert.ok(kinds.lastIndexOf("translation") < done, "every frame before Done");
  driver.close();
});

test("a statement beside a tool call is translated in the background and settled before Done", async () => {
  const { driver, sdk, out, requested } = harness({ dictionary: { "Let me look.": "我看看。" }, translation: TRANSLATING });
  await driver.handle({ type: "start", config: { cwd: "/w", configDir: join(scratch, "cc"), model: "claude-haiku-5-5" } });
  await driver.handle({ type: "send", uuid: "u-1", text: "ok" });
  await settle();
  // CC sends one SDK message per content block of the API message.
  sdk.state.feed(
    init(),
    assistant("msg-1", [{ type: "text", text: "Let me look." }]),
    assistant("msg-1", [{ type: "tool_use", id: "toolu_1", name: "Read", input: { file_path: "/w/a" } }]),
    { type: "user", parent_tool_use_id: null, message: { role: "user", content: [{ type: "tool_result", tool_use_id: "toolu_1", content: "x" }] } },
    assistant("msg-2", [{ type: "text", text: "Let me look." }]),
    result({ result: "Let me look." }),
  );
  await settle();
  const frames = out.filter((f) => f.type === "event" && f.event.type === "translation").map((f) => f.event);
  const step = frames.filter((frame) => frame.source);
  assert.ok(step.length >= 2);
  assert.ok(step.every((frame) => frame.source === "Let me look."));
  assert.deepEqual(step.at(-1), { type: "translation", source: "Let me look.", text: "Let me look.\n\n---\n\n我看看。" });
  // The final answer (msg-2) is a v1 frame of its own.
  assert.deepEqual(frames.filter((frame) => !frame.source).at(-1), { type: "translation", text: "Let me look.\n\n---\n\n我看看。" });
  assert.equal(requested.filter((text) => text === "Let me look.").length, 2, "one request per message");
  const kinds = out.filter((f) => f.type === "event").map((f) => f.event.type);
  assert.ok(kinds.lastIndexOf("translation") < kinds.lastIndexOf("done"));
  driver.close();
});

test("without translation for the chat's model, prompts and answers pass unchanged", async () => {
  const { driver, sdk, events, requested } = harness({ translation: { ...TRANSLATING, enabledModels: ["openai/gpt-6-sol"] } });
  await driver.handle({ type: "start", config: { cwd: "/w", configDir: join(scratch, "cc"), model: "claude-haiku-5-5" } });
  await driver.handle({ type: "send", uuid: "u-1", text: "发布新版本" });
  await settle();
  sdk.state.feed(init(), assistant("msg-1", [{ type: "text", text: "Done." }]), result());
  await settle();
  assert.equal(sdk.state.pushed[0].message.content, "发布新版本");
  assert.deepEqual(requested, []);
  assert.deepEqual(events("translation"), []);
  assert.equal(events("done").length, 1);
  driver.close();
});

test("ask_user is shown translated and answered in the agent's words through the driver's tool", async () => {
  let shown;
  const askTool = {
    name: "ask_user",
    label: "ask_user",
    description: "ask",
    parameters: { type: "object", properties: { question: { type: "string" } }, required: ["question"] },
    exposure: "model-only",
    runtimes: ["claude"],
    async handler(args) {
      shown = structuredClone(args);
      return { content: [{ type: "text", text: "User answered: 好" }], details: { question: args.question, options: [], response: { kind: "freeform", text: "好" }, cancelled: false } };
    },
  };
  const { driver, sdk } = harness({ dictionary: { "Ship it?": "发布吗？", 好: "Yes" }, translation: TRANSLATING, tools: [askTool] });
  await driver.handle({ type: "start", config: { cwd: "/w", configDir: join(scratch, "cc"), model: "claude-haiku-5-5" } });
  const handler = sdk.state.tools.get("ask_user");
  const reply = await handler({ question: "Ship it?" }, { _meta: { "claudecode/toolUseId": "toolu_ask" } });
  assert.deepEqual(shown, { question: "发布吗？" });
  assert.deepEqual(reply.content, [{ type: "text", text: "User answered: Yes" }]);
  driver.close();
});

test("Fast mode: the run's request at start, then the chat's toggle; /fast is the driver's own command", async () => {
  const { driver, sdk, events } = harness({ sdkOptions: { fastModels: { "claude-opus-5-5": true } } });
  await driver.handle({ type: "start", config: { cwd: "/w", configDir: join(scratch, "cc"), model: "claude-opus-5-5", fastMode: true } });
  assert.equal(sdk.state.options.settings.fastMode, true, "settings.fastMode at start");
  assert.deepEqual(
    driver.chatHost.transcript().filter((entry) => entry.type === "custom").map((entry) => [entry.customType, entry.data.enabled]),
    [["cypher-fast-mode.requested", true], ["gpt-fast-pi.state", true]],
    "recorded in the chat's sidecar, in Pi's formats",
  );
  sdk.state.feed(init({ model: "claude-opus-5-5" }));
  await settle();
  await driver.handle({ type: "send", uuid: "u-fast", text: "/fast" });
  await settle();
  assert.deepEqual(sdk.state.flags, [{ fastMode: false }], "applyFlagSettings, live");
  assert.equal(sdk.state.pushed.length, 0, "Claude Code never sees /fast");
  assert.deepEqual(events("textDelta"), [{ type: "textDelta", text: "Fast mode disabled." }]);
  assert.deepEqual(events("done").at(-1), { type: "done", status: "completed", result: "Fast mode disabled.", error: null, sessionId: "sess-1" });

  // The engine's level frame sets the switch to a value; a change is recorded and told.
  await driver.handle({ type: "level", fastMode: true });
  assert.deepEqual(sdk.state.flags.at(-1), { fastMode: true });
  assert.deepEqual(events("notice").at(-1), { type: "notice", level: "info", text: "Fast mode enabled." });
  assert.equal(driver.chatHost.transcript().filter((entry) => entry.customType === "gpt-fast-pi.state").at(-1).data.enabled, true);
  driver.close();
});

test("/fast on and /fast off set the chat's switch (bare /fast toggles); other words get the usage", async () => {
  const { driver, sdk, events } = harness({ sdkOptions: { fastModels: { "claude-opus-5-5": true } } });
  await driver.handle({ type: "start", config: { cwd: "/w", configDir: join(scratch, "cc-fast-args"), model: "claude-opus-5-5", fastMode: null } });
  sdk.state.feed(init({ model: "claude-opus-5-5" }));
  await settle();
  await driver.handle({ type: "send", uuid: "u-on", text: "/fast on" });
  await settle();
  assert.deepEqual(sdk.state.flags.at(-1), { fastMode: true });
  assert.equal(events("textDelta").at(-1).text, "Fast mode enabled.");
  await driver.handle({ type: "send", uuid: "u-on-again", text: "/fast on" });
  await settle();
  assert.equal(events("textDelta").at(-1).text, "Fast mode is already on.");
  await driver.handle({ type: "send", uuid: "u-off", text: "/fast off" });
  await settle();
  assert.deepEqual(sdk.state.flags.at(-1), { fastMode: false });
  assert.equal(events("textDelta").at(-1).text, "Fast mode disabled.");
  await driver.handle({ type: "send", uuid: "u-what", text: "/fast faster" });
  await settle();
  assert.equal(events("textDelta").at(-1).text, "Use /fast to switch Fast mode, or /fast on, /fast off.");
  assert.equal(sdk.state.pushed.length, 0, "Claude Code never sees /fast");
  driver.close();
});

test("Claude Code's own commands are refused, /compact and path-led text pass (docs/design/commands.md §2.3)", async () => {
  const { driver, sdk, events } = harness();
  await driver.handle({ type: "start", config: { cwd: "/w", configDir: join(scratch, "cc-guard"), model: "claude-haiku-5-5", nativeCommands: ["compact"] } });
  // Before Claude Code's init: the known list stands in.
  await driver.handle({ type: "send", uuid: "u-context", text: "/context" });
  await settle();
  assert.equal(sdk.state.pushed.length, 0, "never reaches Claude Code");
  assert.equal(events("textDelta").at(-1).text, "/context is a Claude Code command Cypher doesn't run.");
  assert.equal(events("done").at(-1).status, "completed");
  // The init's list is added: a command this build doesn't know is refused once CC lists it.
  sdk.state.feed(init({ slash_commands: ["compact", "clear", "brand-new-cc-command"] }));
  await settle();
  await driver.handle({ type: "send", uuid: "u-new", text: "/brand-new-cc-command x" });
  await driver.handle({ type: "send", uuid: "u-goal", text: "/goal ship it" });
  await settle();
  assert.equal(sdk.state.pushed.length, 0);
  assert.deepEqual(
    events("textDelta").slice(-2).map((event) => event.text),
    ["/brand-new-cc-command is a Claude Code command Cypher doesn't run.", "/goal is a Claude Code command Cypher doesn't run."],
  );
  await driver.handle({ type: "send", uuid: "u-compact", text: "/compact keep the API notes" });
  await driver.handle({ type: "send", uuid: "u-path", text: "/tmp/x.png what is this" });
  await driver.handle({ type: "send", uuid: "u-perm", text: "/perm" });
  await settle();
  assert.deepEqual(
    sdk.state.pushed.map((message) => message.message.content),
    ["/compact keep the API notes", "/tmp/x.png what is this", "/perm"],
  );
  driver.close();
});

test("an engine without nativeCommands still gets /compact through, and nothing else of Claude Code's", async () => {
  const { driver, sdk, events } = harness();
  await driver.handle({ type: "start", config: { cwd: "/w", configDir: join(scratch, "cc-guard-old"), model: "claude-haiku-5-5" } });
  await driver.handle({ type: "send", uuid: "u-clear", text: "/clear" });
  await driver.handle({ type: "send", uuid: "u-compact", text: "/compact" });
  await settle();
  assert.equal(events("textDelta").at(-1).text, "/clear is a Claude Code command Cypher doesn't run.");
  assert.deepEqual(sdk.state.pushed.map((message) => message.message.content), ["/compact"]);
  driver.close();
});

test("Fast mode: a model without it is named; Claude Code's off state is told once per reason", async () => {
  const { driver, sdk, events } = harness({ sdkOptions: { fastModels: { "claude-haiku-5-5": false } } });
  await driver.handle({ type: "start", config: { cwd: "/w", configDir: join(scratch, "cc"), model: "claude-haiku-5-5", fastMode: null } });
  assert.equal(sdk.state.options.settings.fastMode, false, "no request, no toggle, no default: off");
  sdk.state.feed(init({ fast_mode_state: "off", fast_mode_disabled_reason: "sdk_opt_in_required" }));
  await settle();
  assert.deepEqual(events("notice"), [], "off while the switch is off says nothing");
  await driver.handle({ type: "level", fastMode: true });
  assert.deepEqual(events("notice").at(-1), { type: "notice", level: "warning", text: "Fast mode enabled, but claude-haiku-5-5 does not support it." });
  // What the owner's account reports (probe e): off, extra usage disabled — once, not every turn.
  await driver.handle({ type: "send", uuid: "u-1", text: "hi" });
  sdk.state.feed(result({ fast_mode_state: "off", fast_mode_disabled_reason: "extra_usage_disabled" }));
  await driver.handle({ type: "send", uuid: "u-2", text: "hi" });
  sdk.state.feed(result({ fast_mode_state: "off", fast_mode_disabled_reason: "extra_usage_disabled" }));
  await settle();
  const told = events("notice").filter((notice) => notice.text.includes("extra_usage_disabled"));
  assert.deepEqual(told, [{ type: "notice", level: "warning", text: `Fast mode is on for this chat, but Claude Code is not using it: ${reasonText("extra_usage_disabled")} (extra_usage_disabled).` }]);
  driver.close();
});

test("Fast mode: a resumed chat keeps its last toggle from the sidecar", async () => {
  const first = harness();
  await first.driver.handle({ type: "start", config: { cwd: join(scratch, "resume-cwd"), model: "claude-opus-5-5", configDir: join(scratch, "cc") } });
  first.sdk.state.feed(init({ session_id: "sess-r" }));
  await settle();
  await first.driver.handle({ type: "send", uuid: "u-fast", text: "/fast" });
  await settle();
  first.driver.close();
  const again = harness();
  await again.driver.handle({ type: "start", config: { cwd: join(scratch, "resume-cwd"), model: "claude-opus-5-5", configDir: join(scratch, "cc"), resume: "sess-r", fastMode: null } });
  assert.equal(again.sdk.state.options.settings.fastMode, true);
  again.driver.close();
});

test("the claude-bridge route: a one-off query() whose text deltas stream as Pi's partials", async () => {
  let asked;
  const query = ({ prompt, options }) => {
    asked = { prompt, options };
    return {
      async *[Symbol.asyncIterator]() {
        yield { type: "stream_event", event: { type: "content_block_delta", delta: { type: "text_delta", text: "全部" } } };
        yield { type: "stream_event", event: { type: "content_block_delta", delta: { type: "text_delta", text: "完成。" } } };
        yield { type: "assistant", message: { content: [{ type: "text", text: "全部完成。" }] } };
        yield { type: "result", subtype: "success", is_error: false, result: "全部完成。" };
      },
    };
  };
  const models = translationModels({ query, env: () => ({ A: "1" }), cwd: () => "/tmp/x" });
  const model = models.find("claude-bridge", "claude-haiku-5-5");
  assert.equal(model.id, "claude-haiku-5-5");
  assert.equal(models.find("p", "x"), undefined, "no Pi registry: other providers are not reachable");
  const stream = models.stream(model, { systemPrompt: "SYS", messages: [{ role: "user", content: "All done.", timestamp: 0 }] }, {});
  const partials = [];
  for await (const event of stream) partials.push(event.partial.content[0].text);
  assert.deepEqual(partials, ["全部", "全部完成。"]);
  assert.deepEqual(await stream.result(), { stopReason: "stop", content: [{ type: "text", text: "全部完成。" }] });
  assert.equal(asked.prompt, "All done.");
  assert.deepEqual(
    { model: asked.options.model, tools: asked.options.tools, systemPrompt: asked.options.systemPrompt, maxTurns: asked.options.maxTurns, thinking: asked.options.thinking, partial: asked.options.includePartialMessages, persist: asked.options.persistSession, cwd: asked.options.cwd, env: asked.options.env },
    { model: "claude-haiku-5-5", tools: [], systemPrompt: "SYS", maxTurns: 1, thinking: { type: "disabled" }, partial: true, persist: false, cwd: "/tmp/x", env: { A: "1" } },
  );

  const failing = sdkStream(() => ({ async *[Symbol.asyncIterator]() { yield { type: "result", subtype: "error_during_execution", is_error: true }; } }), "m", { systemPrompt: "", messages: [{ content: "x" }] }, {});
  assert.deepEqual(await failing.result(), { stopReason: "error", errorMessage: "error_during_execution", content: [] });
});

test("side-band frames become the AgentEvents the Pi harness makes of them (status_event's rules)", () => {
  assert.deepEqual(statusEvent("cypher.translation.v1", { version: 1, text: "  Hi\n" }), { type: "translation", text: "Hi" });
  assert.deepEqual(statusEvent("cypher.translation.v1", { version: 2, source: " Let me look. ", text: "看" }), { type: "translation", source: "Let me look.", text: "看" });
  assert.equal(statusEvent("cypher.translation.v1", { version: 2, source: " ", text: "看" }), undefined);
  assert.equal(statusEvent("cypher.translation.v1", { version: 3, text: "x" }), undefined);
  assert.equal(statusEvent("cypher.translation.v1", { version: 1, text: "  " }), undefined);
  assert.equal(statusEvent("cypher.translation.v1", { version: 1, text: "x".repeat(TRANSLATION_STATUS_MAX_BYTES) }), undefined, "over the snapshot cap");
  assert.deepEqual(statusEvent("cypher.translation.input.v1", { version: 1, source: "请解释", text: "Please explain" }), { type: "inputTranslation", source: "请解释", text: "Please explain" });
  assert.equal(statusEvent("cypher.translation.input.v1", { version: 1, source: "", text: "x" }), undefined);
  assert.equal(statusEvent("other", { version: 1, text: "x" }), undefined);
});

test("agent-events-v1 sideBand: every row's status frame becomes exactly its line", () => {
  assert.ok(wire.sideBand.length >= 3);
  for (const row of wire.sideBand) {
    assert.deepEqual({ type: "event", event: statusEvent(row.status.key, row.status.value) }, row.line, row.name);
  }
});
