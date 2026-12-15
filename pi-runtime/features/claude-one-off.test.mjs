// One-off Claude Code completions for helper models (features/claude-one-off.ts,
// docs/design/runtimes.md §15.14): a `claude-bridge/<id>` helper model on a Pi chat (its
// translation model, its permission judge) runs as a one-off query() of the bundle's Agent SDK,
// now that Pi has no claude-bridge provider; every other model stays Pi's registry's.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";

import { agentSdkEntry, lazyQuery, oneOffEnv, piHelperModels, SDK_API } from "./claude-one-off.ts";
import { piTranslationHost } from "../extensions/cypher-translation.ts";
import { deferred } from "../test-support/waits.mjs";

const scratch = realpathSync(mkdtempSync(join(tmpdir(), "claude-one-off-")));
after(() => rmSync(scratch, { recursive: true, force: true }));

/** A query() that answers `reply` and records what it was asked. */
function fakeQuery(reply, asked = []) {
  return (args) => {
    asked.push(args);
    return {
      async *[Symbol.asyncIterator]() {
        yield { type: "assistant", message: { content: [{ type: "text", text: reply }] } };
        yield { type: "result", subtype: "success", is_error: false, result: reply };
      },
      async interrupt() {},
      close() {},
    };
  };
}

const registry = {
  find: (provider, id) => (provider === "openai" ? { provider, id, api: "openai-responses" } : undefined),
  stream: (model, request) => ({
    async *[Symbol.asyncIterator]() {},
    async result() {
      return { stopReason: "stop", content: [{ type: "text", text: `registry:${model.id}:${request.systemPrompt}` }] };
    },
  }),
};

test("a claude-bridge helper model runs as a one-off query; any other is the registry's", async () => {
  const asked = [];
  const models = piHelperModels(() => registry, fakeQuery("from Claude", asked));
  const claude = models.find("claude-bridge", "claude-haiku-5-5");
  assert.equal(claude.api, SDK_API);
  const result = await models.stream(claude, { systemPrompt: "judge", messages: [{ content: "the call" }] }, {}).result();
  assert.equal(result.stopReason, "stop");
  assert.deepEqual(result.content, [{ type: "text", text: "from Claude" }]);
  assert.equal(asked.length, 1);
  const { options } = asked[0];
  assert.equal(asked[0].prompt, "the call");
  assert.equal(options.model, "claude-haiku-5-5");
  assert.deepEqual(options.tools, [], "tool-less");
  assert.equal(options.persistSession, false, "nothing kept");
  assert.deepEqual(options.settingSources, []);
  assert.equal(options.env.ENABLE_CLAUDEAI_MCP_SERVERS, "false");
  assert.ok(options.cwd.endsWith("cypher-claude-judge"), "a private dir, never the chat's");

  const openai = models.find("openai", "gpt-5.5");
  assert.equal(openai.api, "openai-responses");
  const answered = await models.stream(openai, { systemPrompt: "judge", messages: [] }, {}).result();
  assert.deepEqual(answered.content, [{ type: "text", text: "registry:gpt-5.5:judge" }]);
  assert.equal(models.find("anthropic", "x"), undefined);
  assert.equal(asked.length, 1, "no SDK call for the registry's models");
});

test("the env drops a parent session's markers", () => {
  process.env.CLAUDECODE = "1";
  try {
    const env = oneOffEnv();
    assert.equal(env.CLAUDECODE, undefined);
    assert.equal(env.CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC, "1");
  } finally {
    delete process.env.CLAUDECODE;
  }
});

test("Pi's translation host reaches a claude-bridge translation model through the SDK route", () => {
  const ctx = { model: undefined, hasUI: false, modelRegistry: registry, sessionManager: undefined, ui: { notify() {}, setStatus() {} } };
  const host = piTranslationHost({ appendEntry() {} }, ctx);
  assert.equal(host.models.find("claude-bridge", "claude-haiku-5-5").api, SDK_API);
  assert.equal(host.models.find("openai", "gpt-5.5").api, "openai-responses");
});

test("the SDK loads once, on the first call, and a close before it loaded still closes the run", async () => {
  let loads = 0;
  let closed = 0;
  const closing = deferred();
  const query = lazyQuery(async () => {
    loads += 1;
    return (args) => ({
      async *[Symbol.asyncIterator]() {
        yield { type: "result", subtype: "success", result: args.prompt };
      },
      async interrupt() {},
      close() {
        closed += 1;
        closing.resolve();
      },
    });
  });
  assert.equal(loads, 0, "nothing loaded before a call");
  const seen = [];
  for await (const message of query({ prompt: "one", options: {} })) seen.push(message.result);
  for await (const message of query({ prompt: "two", options: {} })) seen.push(message.result);
  assert.deepEqual(seen, ["one", "two"]);
  assert.equal(loads, 1);
  const early = query({ prompt: "three", options: {} });
  early.close();
  // The close waits for the SDK's load, then reaches the run: the fake's close is the event.
  await closing.promise;
  assert.equal(closed, 1);
});

test("the SDK entry: the stage's, else beside the Pi package PI_PACKAGE_DIR points at", () => {
  const runtime = join(scratch, "runtime");
  const sdk = join(runtime, "npm", "node_modules", "@anthropic-ai", "claude-agent-sdk");
  const pi = join(runtime, "npm", "node_modules", "@earendil-works", "pi-coding-agent");
  mkdirSync(sdk, { recursive: true });
  mkdirSync(pi, { recursive: true });
  writeFileSync(join(sdk, "sdk.mjs"), "export function query() {}\n");
  symlinkSync("npm/node_modules/@earendil-works/pi-coding-agent", join(runtime, "pi"));
  assert.equal(agentSdkEntry({ PI_PACKAGE_DIR: join(runtime, "pi") }), join(sdk, "sdk.mjs"));
  assert.equal(agentSdkEntry({ CYPHER_PI_RUNTIME_STAGE: runtime, PI_PACKAGE_DIR: "/nowhere" }), join(sdk, "sdk.mjs"));
  assert.equal(agentSdkEntry({ PI_PACKAGE_DIR: join(scratch, "missing") }), undefined);
  assert.equal(agentSdkEntry({}), undefined);
});
