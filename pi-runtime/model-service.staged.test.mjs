// The background model service on a staged Runtime's own Pi model runtime, against a local
// OpenAI-compatible endpoint (no real provider, no credentials):
//
// CYPHER_PI_RUNTIME_STAGE=<staged runtime> <runtime>/bin/node --test model-service.staged.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
const here = dirname(fileURLToPath(import.meta.url));
const KEY = "staged-test-key-0123456789";

function endpoint() {
  const seen = [];
  const server = createServer((req, res) => {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      const request = JSON.parse(body || "{}");
      seen.push({ request, authorization: req.headers.authorization });
      const user = request.messages?.findLast?.((m) => m.role === "user")?.content;
      const prompt = Array.isArray(user) ? user.map((p) => p.text ?? "").join("") : String(user ?? "");
      const answer = `echo ${prompt}`;
      const delay = /^sleep (\d+)/.exec(prompt)?.[1] ?? 0;
      setTimeout(() => {
        res.writeHead(200, { "content-type": "text/event-stream", connection: "close" });
        const base = { id: "c", object: "chat.completion.chunk", created: 0, model: request.model };
        res.write(`data: ${JSON.stringify({ ...base, choices: [{ index: 0, delta: { role: "assistant", content: answer }, finish_reason: null }] })}\n\n`);
        res.write(`data: ${JSON.stringify({ ...base, choices: [{ index: 0, delta: {}, finish_reason: "stop" }], usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 } })}\n\n`);
        res.end("data: [DONE]\n\n");
      }, Number(delay));
    });
  });
  return new Promise((resolve) => server.listen(0, "127.0.0.1", () => resolve({ server, seen, port: server.address().port })));
}

test("one process answers several requests from Pi's model runtime, with no tools", { skip: !stage && "CYPHER_PI_RUNTIME_STAGE is not set", timeout: 60_000 }, async () => {
  const { server, seen, port } = await endpoint();
  const agent = mkdtempSync(join(tmpdir(), "cypher-model-service-"));
  const model = { reasoning: true, input: ["text"], contextWindow: 128000, maxTokens: 4096, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } };
  writeFileSync(join(agent, "models.json"), JSON.stringify({
    providers: { local: { baseUrl: `http://127.0.0.1:${port}/v1`, api: "openai-completions", apiKey: KEY, models: [{ id: "small", name: "Small", ...model }] } },
  }));
  const child = spawn(join(stage, "bin", "node"), [join(here, "model-service.mjs")], {
    cwd: agent,
    env: { ...process.env, CYPHER_PI_RUNTIME_STAGE: stage, PI_CODING_AGENT_DIR: agent, PI_PACKAGE_DIR: join(stage, "pi") },
    stdio: ["pipe", "pipe", "pipe"],
  });
  let out = "";
  let err = "";
  child.stderr.on("data", (chunk) => (err += chunk));
  const answers = new Map();
  const waiting = new Map();
  child.stdout.on("data", (chunk) => {
    out += chunk;
    for (const line of chunk.toString().split("\n").filter(Boolean)) {
      const answer = JSON.parse(line);
      answers.set(answer.id, answer);
      waiting.get(answer.id)?.(answer);
    }
  });
  const ask = (id, prompt, extra = {}) => new Promise((resolve) => {
    waiting.set(id, resolve);
    child.stdin.write(JSON.stringify({ id, model: "local/small", prompt, reasoning: "minimal", timeoutMs: 30000, ...extra }) + "\n");
  });
  try {
    const first = await Promise.all([ask("1", "sleep 300 one"), ask("2", "two"), ask("3", "sleep 100 three")]);
    assert.deepEqual(first.map((a) => [a.id, a.ok, a.text]), [["1", true, "echo sleep 300 one"], ["2", true, "echo two"], ["3", true, "echo sleep 100 three"]]);
    assert.deepEqual(await ask("4", "four"), { id: "4", ok: true, text: "echo four" });
    assert.deepEqual(await ask("5", "x", { model: "local/missing" }), { id: "5", ok: false, error: "unknown model" });
    assert.equal(seen.length, 4);
    for (const { request, authorization } of seen) {
      assert.equal(request.model, "small");
      assert.equal(request.tools, undefined, "a plain completion offers no tools");
      assert.equal(authorization, `Bearer ${KEY}`);
    }
    // The answers came back as they finished.
    assert.deepEqual(out.trim().split("\n").slice(0, 3).map((l) => JSON.parse(l).id), ["2", "3", "1"]);
    assert.ok(!out.includes(KEY) && !err.includes(KEY), "the key never reaches stdout or stderr");
    // stdin closed (the engine let it go): it ends.
    const exited = new Promise((resolve) => child.on("exit", (code) => resolve(code)));
    child.stdin.end();
    assert.equal(await exited, 0);
  } finally {
    child.kill("SIGKILL");
    server.close();
  }
});
