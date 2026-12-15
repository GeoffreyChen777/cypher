// Unit tests for agy-driver/judge.ts: small-model picking, fail-closed env, prompt capping,
// JSON parsing, abort handling, and TranslationStream wrapper (no real `agy` needed).
import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { test } from "node:test";

import {
  agyOneOffEnv,
  agyPrintComplete,
  agyPrintStream,
  formatAgyPrompt,
  parseAgyPrintOutput,
  pickAgyJudgeModel,
} from "./judge.ts";

function fakeSpawn(behavior) {
  const calls = [];
  const spawn = (command, args, options) => {
    calls.push({ command, args: [...args], options });
    const child = new EventEmitter();
    child.stdout = new PassThrough();
    child.stderr = new PassThrough();
    child.killedWith = [];
    child.kill = (sig = "SIGTERM") => {
      child.killedWith.push(sig);
      if (behavior.onKill) behavior.onKill(child, sig);
      return true;
    };
    queueMicrotask(() => behavior.run(child, { command, args, options }));
    return child;
  };
  return { spawn, calls };
}

test("pickAgyJudgeModel prefers non-excluded hydrogen models, else current model, else undefined", () => {
  assert.equal(
    pickAgyJudgeModel(
      [
        ["gemini-4-neon", "Gemini 4 Neon"],
        ["gemini-4-hydrogen-compact", "Gemini 4 Hydrogen Compact"],
        ["gemini-4-hydrogen", "Gemini 4 Hydrogen"],
      ],
      "gemini-4-neon",
    ),
    "gemini-4-hydrogen",
  );
  assert.equal(
    pickAgyJudgeModel([["gemini-4-hydrogen-internal", "Internal"], ["gemini-4-neon", "Gemini 4 Neon"]], "gemini-4-neon"),
    "gemini-4-neon",
  );
  assert.equal(pickAgyJudgeModel([], undefined), undefined);
  assert.equal(pickAgyJudgeModel(["claude-opus-5-5", "gemini-4-hydrogen"]), "gemini-4-hydrogen");
});

test("agyOneOffEnv sets fail-closed hook env and strips chat/session vars", () => {
  const env = agyOneOffEnv({
    PATH: "/usr/bin",
    CYPHER_CHAT_ID: "chat-1",
    CYPHER_ENGINE_SOCKET: "/tmp/engine.sock",
    CYPHER_AGY_SIDECAR_FILE: "/tmp/sidecar.jsonl",
    PI_SUBAGENT_AGENT: "planner",
  });
  assert.equal(env.CYPHER_AGY_SOCKET, "deny");
  assert.equal(env.CYPHER_AGY_HOOK, "");
  assert.equal(env.CYPHER_AGY_NODE, "");
  assert.equal(env.CYPHER_CHAT_ID, undefined);
  assert.equal(env.CYPHER_ENGINE_SOCKET, undefined);
  assert.equal(env.CYPHER_AGY_SIDECAR_FILE, undefined);
  assert.equal(env.PI_SUBAGENT_AGENT, undefined);
});

test("formatAgyPrompt includes system prompt, no-tools guard, and caps below maxBytes", () => {
  const small = formatAgyPrompt("You are a reviewer.", "Check `ls`.");
  assert.match(small, /You are a reviewer\./);
  assert.match(small, /Do not call any tools/);
  assert.match(small, /Check `ls`\./);

  const huge = formatAgyPrompt("SYS", "x".repeat(5000), 400);
  assert.ok(Buffer.byteLength(huge, "utf8") <= 400, `byte length ${Buffer.byteLength(huge, "utf8")}`);
  assert.match(huge, /^SYS/);
  assert.match(huge, /\[truncated\]/);
});

test("parseAgyPrintOutput handles clean JSON, leading log noise, and non-JSON errors", () => {
  assert.deepEqual(
    parseAgyPrintOutput('{"conversation_id":"c1","status":"SUCCESS","response":"{\\"decision\\":\\"approve\\"}"}\n'),
    { status: "SUCCESS", response: '{"decision":"approve"}' },
  );
  assert.deepEqual(
    parseAgyPrintOutput('warn: startup noise\n{"status":"SUCCESS","response":"ok"}\n'),
    { status: "SUCCESS", response: "ok" },
  );
  assert.throws(() => parseAgyPrintOutput("not json at all"), /non-JSON/);
  assert.throws(() => parseAgyPrintOutput(""), /empty output/);
});

test("agyPrintComplete passes expected flags, parses SUCCESS response, and handles errors + abort", async () => {
  const ok = fakeSpawn({
    run(child) {
      child.stdout.end(JSON.stringify({ conversation_id: "c1", status: "SUCCESS", response: '{"decision":"approve","reason":"ok"}' }));
      child.emit("close", 0, null);
    },
  });
  const text = await agyPrintComplete("System rules", "Review git status", undefined, {
    model: "gemini-4-hydrogen",
    agyPath: "/usr/local/bin/agy",
    timeoutSec: 30,
    spawn: ok.spawn,
  });
  assert.equal(text, '{"decision":"approve","reason":"ok"}');
  assert.equal(ok.calls.length, 1);
  assert.equal(ok.calls[0].command, "/usr/local/bin/agy");
  const args = ok.calls[0].args;
  assert.deepEqual(args.slice(0, -1), [
    "--model",
    "gemini-4-hydrogen",
    "--effort",
    "low",
    "--output-format",
    "json",
    "--disable-slash-commands",
    "--sandbox",
    "--print-timeout",
    "30s",
    "-p",
  ]);
  assert.match(args.at(-1), /System rules/);
  assert.match(args.at(-1), /Review git status/);
  assert.equal(ok.calls[0].options.env.CYPHER_AGY_SOCKET, "deny");

  // Non-zero exit rejects with stderr detail.
  const fail = fakeSpawn({
    run(child) {
      child.stderr.end("rate limited");
      child.emit("close", 1, null);
    },
  });
  await assert.rejects(
    agyPrintComplete("sys", "prompt", undefined, { spawn: fail.spawn }),
    /rate limited/,
  );

  // Non-SUCCESS status rejects cleanly.
  const badStatus = fakeSpawn({
    run(child) {
      child.stdout.end(JSON.stringify({ status: "ERROR", error: "quota exceeded" }));
      child.emit("close", 0, null);
    },
  });
  await assert.rejects(
    agyPrintComplete("sys", "prompt", undefined, { spawn: badStatus.spawn }),
    /quota exceeded/,
  );

  // AbortSignal sends SIGTERM and resolves undefined.
  const controller = new AbortController();
  let childRef;
  const slow = fakeSpawn({
    run(child) {
      childRef = child;
      controller.abort();
    },
  });
  const aborted = await agyPrintComplete("sys", "prompt", controller.signal, { spawn: slow.spawn });
  assert.equal(aborted, undefined);
  assert.deepEqual(childRef.killedWith, ["SIGTERM"]);
});

test("agyPrintStream yields text_delta and resolves stop result", async () => {
  const ok = fakeSpawn({
    run(child) {
      child.stdout.end(JSON.stringify({ status: "SUCCESS", response: "你好世界" }));
      child.emit("close", 0, null);
    },
  });
  const stream = agyPrintStream(
    "gemini-4-hydrogen",
    { systemPrompt: "Translate to Chinese", messages: [{ content: "Hello world" }] },
    { spawn: ok.spawn },
  );
  const chunks = [];
  for await (const event of stream) chunks.push(event);
  assert.equal(chunks.length, 1);
  assert.equal(chunks[0].type, "text_delta");
  assert.equal(chunks[0].partial.content[0].text, "你好世界");
  const result = await stream.result();
  assert.equal(result.stopReason, "stop");
  assert.equal(result.content[0].text, "你好世界");
});
