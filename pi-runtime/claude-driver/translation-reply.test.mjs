// The answer of a Claude chat comes back translated (docs/design/runtimes.md §15.9): the setup
// of the phase 2b live smoke (§15.7) — `sourceLanguage: auto`, the claude-bridge Haiku as the
// translation model (a one-off query()), a Chinese prompt — through the driver with a fake
// query(). Live, the prompt went out in English but no answer frame came back: with an `auto`
// source the answer's language is the one learned from the prompt, and it was learned only from
// a reliable answer of the engine's detector. When the detector gave none, the prompt was still
// translated (undetected text always is) and the answer was skipped without a word.
//
// Its own file: the module keeps the user's language per process, so these cases must not share
// one with modes.test.mjs.
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { pathToFileURL } from "node:url";

import { Driver } from "./driver.ts";
import { translationModels } from "./models.ts";
import { ChatTranslation } from "./translation.ts";
import { scriptLanguage } from "../features/translation.ts";

// Never a real engine's socket from a test.
delete process.env.CYPHER_ENGINE_CLIENT_MODULE;
delete process.env.CYPHER_ENGINE_SOCKET;
const scratch = mkdtempSync(join(tmpdir(), "cypher-claude-reply-test-"));
const settle = async () => {
  for (let i = 0; i < 40; i++) await new Promise((resolve) => setImmediate(resolve));
  await new Promise((resolve) => setTimeout(resolve, 20));
};

function fakeZ() {
  const chain = () => {
    const node = new Proxy(function () {}, { get: (_target, key) => (key === "then" ? undefined : () => node), apply: () => node });
    return node;
  };
  return new Proxy({}, { get: () => () => chain() });
}

/** The chat's query(): records what the driver pushes, yields what the test feeds. */
function fakeSdk() {
  const state = { pushed: [], closed: false, feed: undefined };
  const queue = [];
  let wake;
  state.feed = (...messages) => {
    queue.push(...messages);
    wake?.();
  };
  const query = ({ prompt }) => {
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
      async applyFlagSettings() {},
      async supportedModels() {
        return [];
      },
    };
  };
  return { state, query, sdk: { z: fakeZ(), tool: (name) => ({ name }), createSdkMcpServer: (options) => ({ type: "sdk", name: options.name, instance: {} }) } };
}

/** The translation model as claude-bridge Haiku is reached from a Claude chat: a one-off query()
 *  whose text deltas stream (models.ts sdkStream). It answers from `dictionary`. */
function haiku(dictionary, asked) {
  return ({ prompt, options }) => {
    asked.push({ prompt, model: options.model, system: options.systemPrompt });
    const text = dictionary[prompt] ?? prompt;
    return {
      async *[Symbol.asyncIterator]() {
        yield { type: "stream_event", event: { type: "content_block_delta", delta: { type: "text_delta", text: text.slice(0, 2) } } };
        yield { type: "stream_event", event: { type: "content_block_delta", delta: { type: "text_delta", text: text.slice(2) } } };
        yield { type: "assistant", message: { content: [{ type: "text", text }] } };
        yield { type: "result", subtype: "success", is_error: false, result: text };
      },
    };
  };
}

const LIVE_SETTINGS = {
  sourceLanguage: "auto",
  targetLanguage: "English",
  translationModel: "claude-bridge/claude-haiku-5-5",
  enabledModels: ["claude-bridge/claude-haiku-5-5"],
  outputMode: "append",
  translateUserMessages: true,
  translateFinalResponses: true,
  translateIntermediateResponses: false,
};

function harness(dictionary) {
  const agentDir = mkdtempSync(join(scratch, "agent-"));
  writeFileSync(join(agentDir, "translation.json"), JSON.stringify(LIVE_SETTINGS));
  process.env.PI_CODING_AGENT_DIR = agentDir;
  const sdk = fakeSdk();
  const out = [];
  const asked = [];
  let n = 0;
  const driver = new Driver({
    query: sdk.query,
    sdk: sdk.sdk,
    write: (frame) => out.push(JSON.parse(JSON.stringify(frame))),
    versions: { sdk: "0.3.321", cli: "2.1.321" },
    tools: async () => [],
    permissions: () => ({ async syncLevel() {}, enforcing: false, floorOnly: false, config: { tools: { overrides: {}, mcp: "elevate" }, judge: {} }, async gateTool() {}, useHost() {}, reload() {}, setTurn() {}, async stopProxy() {} }),
    mint: () => `m${++n}`,
    pidFile: join(scratch, `pids-${Math.random()}.jsonl`),
    exit: () => {},
    interruptFallbackMs: 50,
    agentDir,
    // As runtime.ts builds it: the claude-bridge route through a one-off query().
    translation: (self) =>
      new ChatTranslation({
        model: () => self.config?.model ?? undefined,
        sessionId: () => self.mapper?.sessionId ?? undefined,
        event: (event) => out.push({ type: "event", event: JSON.parse(JSON.stringify(event)) }),
        appendEntry: (type, data) => self.chatHost.appendEntry(type, data),
        models: translationModels({ query: haiku(dictionary, asked), env: () => ({}), cwd: () => scratch }),
      }),
  });
  const events = (type) => out.filter((frame) => frame.type === "event" && frame.event.type === type).map((frame) => frame.event);
  return { driver, sdk, out, asked, events };
}

const init = () => ({ type: "system", subtype: "init", session_id: "sess-1", model: "claude-haiku-5-5", cwd: "/w", tools: ["Read"], slash_commands: [] });
const answer = (text) => [
  { type: "assistant", parent_tool_use_id: null, message: { id: "msg-1", model: "claude-haiku-5-5", content: [{ type: "thinking", thinking: "" }] } },
  { type: "assistant", parent_tool_use_id: null, message: { id: "msg-1", model: "claude-haiku-5-5", content: [{ type: "text", text }] } },
  { type: "result", subtype: "success", is_error: false, result: text, session_id: "sess-1" },
];

/** One live-shaped turn: a prompt, its answer, and what came out. */
async function turn(prompt, english, dictionary) {
  const chat = harness(dictionary);
  await chat.driver.handle({ type: "start", config: { cwd: "/w", configDir: join(scratch, "cc"), model: "claude-haiku-5-5", reasoning: "low" } });
  await chat.driver.handle({ type: "send", uuid: "u-1", text: prompt });
  await settle();
  chat.sdk.state.feed(init(), ...answer(english));
  await settle();
  chat.driver.close();
  return chat;
}

test("live setup, the engine's detector not answering: the prompt goes out translated AND the answer comes back translated", async () => {
  const prompt = "请用一句话告诉我：你在这个会话里删除的 artifact 叫什么名字?";
  const english = 'The artifact I deleted was named "phase2b smoke."';
  const { sdk, asked, events, out } = await turn(prompt, english, {
    [prompt]: "In one sentence: what was the name of the artifact you deleted in this session?",
    [english]: "我删除的 artifact 名为“phase2b smoke”。",
  });
  assert.equal(sdk.state.pushed[0].message.content, "In one sentence: what was the name of the artifact you deleted in this session?");
  assert.deepEqual(events("inputTranslation"), [{ type: "inputTranslation", source: prompt, text: "In one sentence: what was the name of the artifact you deleted in this session?" }]);
  // Both directions through the claude-bridge Haiku; the answer back into Chinese.
  assert.deepEqual(asked.map((call) => [call.prompt, call.model]), [
    [prompt, "claude-haiku-5-5"],
    [english, "claude-haiku-5-5"],
  ]);
  assert.match(asked[1].system, /Translate it into Chinese\./);
  const frames = events("translation");
  assert.deepEqual(frames.at(-1), { type: "translation", text: `${english}\n\n---\n\n我删除的 artifact 名为“phase2b smoke”。` });
  const kinds = out.filter((frame) => frame.type === "event").map((frame) => frame.event.type);
  assert.ok(kinds.lastIndexOf("translation") < kinds.lastIndexOf("done"), "every frame before Done");
});

test("live setup, the detector failing on the prompt and answering later: it is asked again at the answer", async () => {
  // A prompt the script rule cannot place (as many Latin letters as Han), so only the detector can.
  const engine = join(scratch, "engine-client.mjs");
  writeFileSync(
    engine,
    `export const calls = [];
     export async function connectEngine() {
       return { async call(method, params) {
         calls.push(params.text);
         if (calls.length === 1) throw new Error("Engine IPC request timed out");
         return /[\\u4e00-\\u9fff]/.test(params.text) ? { language: "cmn", confidence: 0.99, reliable: true } : { language: "eng", confidence: 0.99, reliable: true };
       }, close() {} };
     }`,
  );
  process.env.CYPHER_ENGINE_CLIENT_MODULE = engine;
  process.env.CYPHER_ENGINE_SOCKET = join(scratch, "agent.sock");
  try {
    const prompt = "review 一下 PR";
    const english = "The PR looks good.";
    const { asked, events } = await turn(prompt, english, { [prompt]: "Please review the PR", [english]: "这个 PR 没问题。" });
    const { calls } = await import(pathToFileURL(engine).href);
    assert.deepEqual(calls.slice(0, 2), [prompt, prompt], "the prompt asked about again before the answer");
    assert.equal(asked.length, 2);
    assert.match(asked[1].system, /Translate it into Chinese\./);
    assert.deepEqual(events("translation").at(-1), { type: "translation", text: `${english}\n\n---\n\n这个 PR 没问题。` });
  } finally {
    delete process.env.CYPHER_ENGINE_CLIENT_MODULE;
    delete process.env.CYPHER_ENGINE_SOCKET;
  }
});

test("the script rule: mostly Han words is Chinese; Latin text gets no verdict", () => {
  assert.equal(scriptLanguage("请用一句话告诉我：你在这个会话里删除的 artifact 叫什么名字?"), "cmn");
  assert.equal(scriptLanguage("帮我 fix 一下这个 bug"), "cmn");
  assert.equal(scriptLanguage("review 一下 PR"), undefined);
  assert.equal(scriptLanguage("Fix the crash in the parser."), undefined);
  assert.equal(scriptLanguage("corrige le bug"), undefined);
  assert.equal(scriptLanguage("1234 !!"), undefined);
});
