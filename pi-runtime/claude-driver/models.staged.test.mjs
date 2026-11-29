// The translation model of a Claude chat through Pi's own model runtime, as the staged driver
// builds it (claude-driver/models.ts `piModelRegistry`, docs/design/runtimes.md §7.1): a
// provider and its key in the agent dir's files (models.json + auth.json, as Settings and
// `/login` write them) reach a local OpenAI-compatible server with the key, and the shared
// translation module streams its answer through it; a NewAPI gateway saved through the
// Runtime's provider helper is registered from its bundled extension.
//
// CYPHER_PI_RUNTIME_STAGE=<staged runtime> <runtime>/bin/node --test claude-driver/models.staged.test.mjs
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { piModelRegistry, translationModels } from "./models.ts";
import { ChatTranslation } from "./translation.ts";

// The offline language detector is the engine's: never a real engine's socket from a test
// (a live connection would also keep the process alive). Undetected text always translates.
delete process.env.CYPHER_ENGINE_CLIENT_MODULE;
delete process.env.CYPHER_ENGINE_SOCKET;
const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
const SECRET = "cypher-translation-fixture-key";

/** An OpenAI-compatible server: /v1/models, and /v1/chat/completions streaming `reply`. */
async function gateway(reply) {
  const seen = [];
  const server = createServer((req, res) => {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      seen.push({ method: req.method, url: req.url, authorization: req.headers.authorization, body: body ? JSON.parse(body) : undefined });
      if (req.headers.authorization !== `Bearer ${SECRET}`) {
        res.writeHead(401);
        res.end();
        return;
      }
      if (req.url.endsWith("/models")) {
        res.setHeader("content-type", "application/json");
        res.end(JSON.stringify({ object: "list", data: [{ id: "translator", object: "model" }] }));
        return;
      }
      res.writeHead(200, { "content-type": "text/event-stream" });
      const chunk = (delta, finish = null) => `data: ${JSON.stringify({ id: "c1", object: "chat.completion.chunk", created: 1, model: "translator", choices: [{ index: 0, delta, finish_reason: finish }] })}\n\n`;
      res.write(chunk({ role: "assistant", content: "" }));
      for (const part of reply.match(/.{1,3}/gsu) ?? []) res.write(chunk({ content: part }));
      res.write(chunk({}, "stop"));
      res.end("data: [DONE]\n\n");
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return { server, seen, url: `http://127.0.0.1:${server.address().port}` };
}

test("a Pi provider from models.json + auth.json translates a Claude chat's answer", { skip: !stage }, async () => {
  const { server, seen, url } = await gateway("全部完成。");
  const agent = mkdtempSync(join(tmpdir(), "cypher-claude-models-"));
  try {
    writeFileSync(
      join(agent, "models.json"),
      JSON.stringify({ providers: { lab: { baseUrl: `${url}/v1`, api: "openai-completions", models: [{ id: "translator", name: "Translator", reasoning: false, input: ["text"], contextWindow: 32000, maxTokens: 4096, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }] } } }),
    );
    writeFileSync(join(agent, "auth.json"), JSON.stringify({ lab: { type: "api_key", key: SECRET } }), { mode: 0o600 });
    writeFileSync(
      join(agent, "translation.json"),
      JSON.stringify({ sourceLanguage: "Chinese", targetLanguage: "English", translationModel: "lab/translator", enabledModels: ["claude-bridge/claude-opus-5-5"], translateFinalResponses: true }),
    );
    process.env.PI_CODING_AGENT_DIR = agent;
    const registry = await piModelRegistry(stage, agent, agent);
    assert.ok(registry.find("lab", "translator"), "the models.json provider is in the registry");
    const events = [];
    const translation = new ChatTranslation({
      model: () => "claude-opus-5-5",
      sessionId: () => "s-1",
      event: (event) => events.push(event),
      appendEntry: () => {},
      models: translationModels({ query: () => assert.fail("not a claude-bridge model"), registry: () => registry }),
    });
    await translation.assistant({ type: "assistant", message: { id: "m1", content: [{ type: "text", text: "All done." }] } });
    await translation.settle(false);
    const request = seen.find((entry) => entry.url.endsWith("/chat/completions"));
    assert.ok(request, JSON.stringify(seen));
    assert.equal(request.authorization, `Bearer ${SECRET}`, "the key from auth.json");
    assert.equal(request.body.model, "translator");
    assert.equal(request.body.messages.at(-1).content, "<text>\nAll done.\n</text>", "the text between its tags");
    assert.match(JSON.stringify(request.body.messages[0]), /translation engine/);
    const frames = events.filter((event) => event.type === "translation");
    assert.ok(frames.length >= 2, JSON.stringify(events));
    assert.deepEqual(frames.at(-1), { type: "translation", text: "All done.\n\n---\n\n全部完成。" });
    assert.deepEqual(events.filter((event) => event.type === "notice"), []);
  } finally {
    server.close();
  }
});

// Phase 2b left this a todo: on the 1.5.2.6 stage `find` came back empty in about half the runs.
// The cause was a race (claude-driver/models.ts): each registration starts a refresh of its own
// that rebuilds every provider with an empty catalogue first, and one still running after the
// driver's refresh had finished left the gateway without models. Built several times, since a
// race shows only in some runs.
test("a NewAPI gateway saved through the Runtime's provider helper is reachable from a Claude chat", { skip: !stage }, async () => {
  const { server, url } = await gateway("x");
  const agent = mkdtempSync(join(tmpdir(), "cypher-claude-newapi-"));
  try {
    mkdirSync(join(agent, "extension-settings"), { recursive: true });
    writeFileSync(join(agent, "extension-settings/provider-newapi.json"), JSON.stringify({ version: 1, providers: {}, settings: { onboardingWarnCountdown: 0 } }));
    const env = { HOME: agent, PATH: process.env.PATH, TMPDIR: tmpdir(), PI_OFFLINE: "1", PI_CODING_AGENT_DIR: agent, PI_PACKAGE_DIR: join(stage, "pi") };
    const child = spawn(process.execPath, [join(stage, "provider-service.mjs")], { cwd: agent, env, stdio: ["pipe", "pipe", "pipe"] });
    let output = "";
    child.stdout.on("data", (data) => (output += data));
    child.stdin.end(JSON.stringify({ action: "save", id: "gate", baseUrl: url, apiKey: SECRET }));
    assert.equal(await new Promise((resolve) => child.on("close", resolve)), 0, output);
    process.env.PI_CODING_AGENT_DIR = agent;
    for (let run = 0; run < 4; run++) {
      const registry = await piModelRegistry(stage, agent, agent);
      // At once, as the driver uses it: no refresh may still be emptying the catalogue.
      const model = translationModels({ query: () => assert.fail("no SDK call"), registry: () => registry }).find("gate", "translator");
      assert.ok(model, `run ${run}: the NewAPI extension registered the gateway and its stored catalogue is restored`);
      assert.equal(model.provider, "gate");
      assert.equal(model.baseUrl, url);
    }
  } finally {
    server.close();
  }
});
