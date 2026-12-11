// The background model service's protocol and routing (model-service.mjs), over fakes: no
// staged Runtime needed. model-service.staged.test.mjs runs it on a staged Runtime's Pi.
import { test } from "node:test";
import assert from "node:assert/strict";
import { PassThrough } from "node:stream";

import { LIMITS, createService, parseRequest, serve } from "./model-service.mjs";

const text = (value) => ({ stopReason: "stop", content: [{ type: "text", text: value }] });

function fakeRegistry(calls, { fail } = {}) {
  return {
    find: (provider, id) => (provider === "fake" ? { provider, id, reasoning: id !== "plain" } : undefined),
    streamSimple(model, context, options) {
      calls.push({ model: `${model.provider}/${model.id}`, context, options });
      return {
        async result() {
          const wait = /^sleep (\d+)/.exec(context.messages[0].content);
          if (wait) await new Promise((resolve) => setTimeout(resolve, Number(wait[1])));
          if (fail) return { stopReason: "error", errorMessage: "401 key sk-secret-123 rejected", content: [] };
          return text(`${model.id}:${context.messages[0].content}`);
        },
      };
    },
  };
}

function harness(options = {}) {
  const calls = [];
  const written = [];
  let builds = 0;
  const service = createService({
    registry: async () => {
      builds += 1;
      if (options.brokenBuilds && builds <= options.brokenBuilds) throw new Error("auth.json unreadable");
      return fakeRegistry(calls, options);
    },
    sdkStream: (model, context, { signal }) => {
      calls.push({ sdk: model, context, signal });
      return { result: async () => text(`sdk ${model}:${context.messages[0].content}`) };
    },
    write: (message) => written.push(message),
  });
  return { service, calls, written, builds: () => builds };
}

const line = (request) => JSON.stringify({ model: "fake/mini", ...request });

test("requests are checked before anything runs", () => {
  assert.throws(() => parseRequest("not json"), /not JSON/);
  assert.throws(() => parseRequest(line({ prompt: "x" })), /missing id/);
  assert.throws(() => parseRequest(line({ id: "1", model: "mini", prompt: "x" })), /provider\/model/);
  assert.throws(() => parseRequest(line({ id: "1", prompt: "" })), /missing prompt/);
  assert.throws(() => parseRequest("x".repeat(LIMITS.maxLine + 1)), /too large/);
  const parsed = parseRequest(line({ id: 3, prompt: "p", maxTokens: 10 ** 9, timeoutMs: 10 ** 9, reasoning: "minimal" }));
  assert.equal(parsed.maxTokens, LIMITS.maxTokens);
  assert.equal(parsed.timeoutMs, LIMITS.timeoutMs);
  assert.equal(parsed.minimal, true);
  assert.equal(parseRequest(line({ id: 3, prompt: "p", reasoning: null })).minimal, false);
});

test("one model runtime serves every request, built once, with no tools and the least thinking", async () => {
  const { service, calls, written, builds } = harness();
  await Promise.all([
    service.handle(line({ id: "1", prompt: "one", reasoning: "minimal" })),
    service.handle(line({ id: "2", prompt: "two", system: "be brief" })),
    service.handle(line({ id: "3", model: "fake/plain", prompt: "three", reasoning: "minimal" })),
  ]);
  assert.equal(builds(), 1);
  assert.deepEqual(written.map((m) => [m.id, m.ok, m.text]).sort(), [["1", true, "mini:one"], ["2", true, "mini:two"], ["3", true, "plain:three"]]);
  const [one, two, three] = ["one", "two", "three"].map((p) => calls.find((c) => c.context.messages[0].content === p));
  assert.equal(one.options.reasoning, "minimal");
  assert.equal(two.options.reasoning, undefined); // not asked: the model's default
  assert.equal(three.options.reasoning, undefined); // a model without thinking levels
  assert.equal(two.context.systemPrompt, "be brief");
  for (const call of calls) assert.equal(call.context.tools, undefined);
});

test("answers carry their own id and come back as they finish", async () => {
  const { service, written } = harness();
  await Promise.all([
    service.handle(line({ id: "slow", prompt: "sleep 60 slow" })),
    service.handle(line({ id: "fast", prompt: "fast" })),
  ]);
  assert.deepEqual(written.map((m) => m.id), ["fast", "slow"]);
});

test("the Claude subscription runs as the SDK one-off, never through Pi's runtime", async () => {
  const { service, calls, written, builds } = harness();
  await service.handle(line({ id: "c", model: "claude-bridge/claude-haiku-4-5", prompt: "hi" }));
  assert.deepEqual(written, [{ id: "c", ok: true, text: "sdk claude-haiku-4-5:hi" }]);
  assert.equal(calls[0].sdk, "claude-haiku-4-5");
  assert.ok(calls[0].signal instanceof AbortSignal);
  assert.equal(builds(), 0);
});

test("errors are generic: a provider's message (and anything in it) never comes back", async () => {
  const { service, written } = harness({ fail: true });
  await service.handle(line({ id: "e", prompt: "x" }));
  await service.handle(line({ id: "u", model: "nobody/model", prompt: "x" }));
  await service.handle('{"id":"b","model":"bad","prompt":"x"}');
  assert.deepEqual(written, [
    { id: "e", ok: false, error: "the model returned an error" },
    { id: "u", ok: false, error: "unknown model" },
    { id: "b", ok: false, error: "model must be provider/model" },
  ]);
  assert.ok(!JSON.stringify(written).includes("sk-secret"));
});

test("a model runtime that failed to build is built again by the next request", async () => {
  const { service, written, builds } = harness({ brokenBuilds: 1 });
  await service.handle(line({ id: "1", prompt: "a" }));
  await service.handle(line({ id: "2", prompt: "b" }));
  assert.deepEqual(written, [
    { id: "1", ok: false, error: "Pi's model runtime is unavailable" },
    { id: "2", ok: true, text: "mini:b" },
  ]);
  assert.equal(builds(), 2);
});

test("a request past its time is answered as timed out", async () => {
  const { service, written } = harness();
  await service.handle(line({ id: "t", prompt: "sleep 200 x", timeoutMs: 20 }));
  assert.deepEqual(written, [{ id: "t", ok: false, error: "timed out" }]);
});

test("serve reads lines split across chunks, runs them at once and ends with stdin", async () => {
  const { service, written } = harness();
  const input = new PassThrough();
  const ended = new Promise((resolve) => serve(service, input, resolve));
  input.write(line({ id: "1", prompt: "sleep 40 a" }) + "\n" + line({ id: "2", prompt: "b" }).slice(0, 10));
  input.write(line({ id: "2", prompt: "b" }).slice(10) + "\r\n\n");
  input.end();
  await (await ended);
  assert.deepEqual(written.map((m) => m.id), ["2", "1"]);
});
