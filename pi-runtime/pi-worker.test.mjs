// Unit tests for the shared multiplexed Pi worker protocol (`pi-worker.mjs`),
// per-session AsyncLocalStorage isolation (`session-context.ts`), per-session
// bash process-group ownership (`session-pgroups.ts`), translation state
// isolation (`features/translation.ts`), and minimal/locked extension filtering.
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { PassThrough } from "node:stream";
import { test } from "node:test";

import {
  createWorker,
  disabledBuiltinsForSession,
  serveWorker,
  shouldLoadExtensionPath,
} from "./pi-worker.mjs";
import {
  createSessionContext,
  currentSessionContext,
  FS_HOOK_SYMBOL,
  installSessionFsHook,
  overlaySessionBashEnv,
  runWithSessionContext,
  sessionEnv,
} from "./session-context.ts";
import { SessionProcessGroups } from "./session-pgroups.ts";
import {
  settleSteps,
  transformFinalMessage,
  transformInput,
  translateAsk,
  translateAskResult,
} from "./features/translation.ts";
import { deferred, drain, progress } from "./test-support/waits.mjs";

async function waitProcessGone(pid, timeoutMs = 5_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      process.kill(pid, 0);
    } catch (err) {
      if (err?.code === "ESRCH") return;
      throw err;
    }
    await drain();
  }
  assert.throws(() => process.kill(pid, 0), { code: "ESRCH" });
}

test("worker protocol: multiplexes concurrent sessions, routes rpc/level/backgroundActivity, and isolates close", async () => {
  const emitted = [];
  const opened = new Map();
  const frames = progress();

  const worker = createWorker({
    write: (frame) => {
      emitted.push(frame);
      frames.bump();
    },
    memoryUsage: () => ({ rss: 42 * 1024 * 1024, heapUsed: 12 * 1024 * 1024 }),
    async openSession(frame, callbacks) {
      const state = {
        cwd: frame.cwd,
        rpc: [],
        levels: [],
        closed: false,
        callbacks,
      };
      opened.set(frame.sessionKey, state);
      return {
        async sendRpc(payload) {
          state.rpc.push(payload);
          if (payload.type === "prompt") {
            callbacks.emitRpc({ id: payload.id, type: "response", command: "prompt", success: true });
            callbacks.emitRpc({ type: "text_echo", message: `${frame.sessionKey}:${payload.message}` });
          } else if (payload.type === "bg_on") {
            callbacks.emitBackgroundActivity(true);
          } else if (payload.type === "bg_off") {
            callbacks.emitBackgroundActivity(false);
          }
        },
        setLevel(level) {
          state.levels.push(level);
        },
        async close() {
          state.closed = true;
        },
      };
    },
  });

  const input = new PassThrough();
  let ended = false;
  const done = new Promise((resolve) => {
    serveWorker(worker, input, async (settled) => {
      await settled;
      ended = true;
      resolve();
    });
  });

  const send = (obj) => input.write(`${JSON.stringify(obj)}\n`);
  send({ type: "open", requestId: "o1", sessionKey: "s1", cwd: "/tmp/a" });
  send({ type: "open", requestId: "o2", sessionKey: "s2", cwd: "/tmp/b" });
  await frames.until(
    () =>
      emitted.some((f) => f.type === "open_result" && f.requestId === "o1") &&
      emitted.some((f) => f.type === "open_result" && f.requestId === "o2"),
    "both sessions opened",
  );

  // Duplicate sessionKey is rejected cleanly without harming the existing session.
  send({ type: "open", requestId: "o2-dup", sessionKey: "s2", cwd: "/tmp/c" });
  send({ type: "rpc", sessionKey: "s1", payload: { id: "p1", type: "prompt", message: "hello" } });
  send({ type: "rpc", sessionKey: "s2", payload: { id: "p2", type: "prompt", message: "world" } });
  send({ type: "level", sessionKey: "s2", level: "read-only" });
  send({ type: "rpc", sessionKey: "s1", payload: { type: "bg_on" } });
  send({ type: "rpc", sessionKey: "s1", payload: { type: "bg_off" } });
  send({ type: "stats", requestId: "st1" });
  await frames.until((() => emitted.some((f) => f.type === "stats" && f.requestId === "st1")), "stats st1");

  send({ type: "close", requestId: "c1", sessionKey: "s1" });
  await frames.until(() => emitted.some((f) => f.type === "closed" && f.requestId === "c1"), "closed c1");
  // Session s2 stays alive after s1 closes.
  send({ type: "rpc", sessionKey: "s2", payload: { id: "p3", type: "prompt", message: "still-here" } });
  send({ type: "close", requestId: "c2", sessionKey: "s2" });
  // Malformed JSON and unknown frame produce structured error frames without crashing.
  input.write("{bad json\n");
  send({ type: "bogus", requestId: "bad1" });
  input.end();
  await done;

  assert.equal(ended, true);
  assert.equal(opened.get("s1").closed, true);
  assert.equal(opened.get("s2").closed, true);
  assert.deepEqual(opened.get("s1").levels, []);
  assert.deepEqual(opened.get("s2").levels, ["read-only"]);

  assert.ok(emitted.some((f) => f.type === "open_result" && f.requestId === "o1" && f.ok === true));
  assert.ok(emitted.some((f) => f.type === "open_result" && f.requestId === "o2" && f.ok === true));
  assert.ok(emitted.some((f) => f.type === "open_result" && f.requestId === "o2-dup" && f.ok === false));
  assert.ok(emitted.some((f) => f.type === "rpc" && f.sessionKey === "s1" && f.payload.message === "s1:hello"));
  assert.ok(emitted.some((f) => f.type === "rpc" && f.sessionKey === "s2" && f.payload.message === "s2:world"));
  assert.ok(emitted.some((f) => f.type === "rpc" && f.sessionKey === "s2" && f.payload.message === "s2:still-here"));
  assert.ok(emitted.some((f) => f.type === "backgroundActivity" && f.sessionKey === "s1" && f.active === true));
  assert.ok(emitted.some((f) => f.type === "backgroundActivity" && f.sessionKey === "s1" && f.active === false));
  assert.ok(
    emitted.some(
      (f) => f.type === "stats" && f.requestId === "st1" && f.openSessions === 2 && f.rssBytes === 42 * 1024 * 1024,
    ),
  );
  assert.ok(emitted.some((f) => f.type === "closed" && f.requestId === "c1" && f.sessionKey === "s1" && f.openSessions === 1));
  assert.ok(emitted.some((f) => f.type === "closed" && f.requestId === "c2" && f.sessionKey === "s2" && f.openSessions === 0 && f.completedSessions === 2));
  assert.ok(emitted.filter((f) => f.type === "error").length >= 2);
});

test("session-context: concurrent ALS sessions isolate env, bash env overlay, FS_HOOK, and close hooks", async () => {
  // Temporarily seed ambient process.env to prove session-context strips per-session keys.
  const prevChat = process.env.CYPHER_CHAT_ID;
  const prevBot = process.env.CYPHER_BOT_ID;
  process.env.CYPHER_CHAT_ID = "ambient-leak";
  process.env.CYPHER_BOT_ID = "ambient-bot";
  try {
    const bgA = [];
    const bgB = [];
    const ctxA = createSessionContext({
      sessionKey: "sess-A",
      cwd: "/tmp/proj-a",
      agentDir: "/tmp/agent-a",
      packageDir: "/tmp/pkg-a",
      env: {
        CYPHER_CHAT_ID: "chat-A",
        CYPHER_TASK_ID: "task-A",
        CYPHER_PERMISSION_LEVEL: "workspace-write",
        CYPHER_OWNER_WORDS: '["alpha"]',
        CYPHER_BOT_ID: "bot-A",
      },
      onBackgroundActivity: (active) => bgA.push(active),
    });
    const ctxB = createSessionContext({
      sessionKey: "sess-B",
      cwd: "/tmp/proj-b",
      agentDir: "/tmp/agent-b",
      packageDir: "/tmp/pkg-b",
      env: {
        CYPHER_CHAT_ID: "chat-B",
        CYPHER_PERMISSION_LEVEL: "read-only",
      },
      onBackgroundActivity: (active) => bgB.push(active),
    });

    const hookCalls = [];
    installSessionFsHook(ctxA, {
      async open(p) { hookCalls.push(`A:open:${p}`); return "A"; },
      async writeFile(p) { hookCalls.push(`A:write:${p}`); },
      async mkdir(p) { hookCalls.push(`A:mkdir:${p}`); },
      async unlink(p) { hookCalls.push(`A:unlink:${p}`); },
    });
    installSessionFsHook(ctxB, {
      async open(p) { hookCalls.push(`B:open:${p}`); return "B"; },
      async writeFile(p) { hookCalls.push(`B:write:${p}`); },
      async mkdir(p) { hookCalls.push(`B:mkdir:${p}`); },
      async unlink(p) { hookCalls.push(`B:unlink:${p}`); },
    });

    const aEntered = deferred();
    const bFinished = deferred();
    const [resA, resB] = await Promise.all([
      runWithSessionContext(ctxA, async () => {
        aEntered.resolve();
        await bFinished.promise;
        const env = sessionEnv();
        const bashEnv = overlaySessionBashEnv({
          PATH: "/usr/bin",
          CYPHER_CHAT_ID: "ambient-leak",
          CYPHER_BOT_ID: "ambient-bot",
          PI_SESSION_ID: "pi-sess-a",
        });
        const hook = globalThis[FS_HOOK_SYMBOL];
        const openRes = await hook.open("/tmp/proj-a/file.txt");
        ctxA.setBackgroundActivity("bash", true);
        ctxA.setBackgroundActivity("subagents", true); // deduplicated
        ctxA.setBackgroundActivity("bash", false); // still true via subagents
        ctxA.setBackgroundActivity("subagents", false); // transitions to false
        return {
          key: currentSessionContext()?.sessionKey,
          chatId: env.CYPHER_CHAT_ID,
          botId: env.CYPHER_BOT_ID,
          level: env.CYPHER_PERMISSION_LEVEL,
          bashChatId: bashEnv.CYPHER_CHAT_ID,
          bashBotId: bashEnv.CYPHER_BOT_ID,
          bashPiSess: bashEnv.PI_SESSION_ID,
          openRes,
        };
      }),
      runWithSessionContext(ctxB, async () => {
        await aEntered.promise;
        const env = sessionEnv();
        const bashEnv = overlaySessionBashEnv({
          PATH: "/usr/bin",
          CYPHER_CHAT_ID: "ambient-leak",
          CYPHER_BOT_ID: "ambient-bot",
          PI_SESSION_ID: "pi-sess-b",
        });
        const hook = globalThis[FS_HOOK_SYMBOL];
        const openRes = await hook.open("/tmp/proj-b/file.txt");
        bFinished.resolve();
        return {
          key: currentSessionContext()?.sessionKey,
          chatId: env.CYPHER_CHAT_ID,
          botId: env.CYPHER_BOT_ID,
          level: env.CYPHER_PERMISSION_LEVEL,
          bashChatId: bashEnv.CYPHER_CHAT_ID,
          bashBotId: bashEnv.CYPHER_BOT_ID,
          bashPiSess: bashEnv.PI_SESSION_ID,
          openRes,
        };
      }),
    ]);

    assert.deepEqual(resA, {
      key: "sess-A",
      chatId: "chat-A",
      botId: "bot-A",
      level: "workspace-write",
      bashChatId: "chat-A",
      bashBotId: "bot-A",
      bashPiSess: "pi-sess-a",
      openRes: "A",
    });
    assert.deepEqual(resB, {
      key: "sess-B",
      chatId: "chat-B",
      botId: undefined,
      level: "read-only",
      bashChatId: "chat-B",
      bashBotId: undefined,
      bashPiSess: "pi-sess-b",
      openRes: "B",
    });
    assert.deepEqual(bgA, [true, false]);
    assert.deepEqual(bgB, []);
    assert.ok(hookCalls.includes("A:open:/tmp/proj-a/file.txt"));
    assert.ok(hookCalls.includes("B:open:/tmp/proj-b/file.txt"));

    let closedA = false;
    ctxA.onClose(() => { closedA = true; });
    await ctxA.runCloseHooks();
    assert.equal(closedA, true);
    assert.equal(ctxA.fsHook, undefined);
    // Closing ctxA must never clear ctxB's hook.
    assert.ok(ctxB.fsHook !== undefined);
    await ctxB.runCloseHooks();
  } finally {
    if (prevChat === undefined) delete process.env.CYPHER_CHAT_ID;
    else process.env.CYPHER_CHAT_ID = prevChat;
    if (prevBot === undefined) delete process.env.CYPHER_BOT_ID;
    else process.env.CYPHER_BOT_ID = prevBot;
  }
});

test("session-pgroups: tracks detached background jobs per session and reaps only the closing session", async () => {
  const dir = mkdtempSync(join(tmpdir(), "cypher-pgroups-test-"));
  const bgA = [];
  const bgB = [];
  const pgA = new SessionProcessGroups({ onBackgroundActivity: (a) => bgA.push(a), pollMs: 50 });
  const pgB = new SessionProcessGroups({ onBackgroundActivity: (a) => bgB.push(a), pollMs: 50 });
  try {
    const outA = [];
    const outB = [];
    const resA = await pgA.operations("call-a", "/bin/bash").exec(
      "sleep 30 </dev/null >/dev/null 2>&1 & echo $!",
      dir,
      { onData: (d) => outA.push(d.toString()) },
    );
    const resB = await pgB.operations("call-b", "/bin/bash").exec(
      "sleep 30 </dev/null >/dev/null 2>&1 & echo $!",
      dir,
      { onData: (d) => outB.push(d.toString()) },
    );
    assert.equal(resA.exitCode, 0);
    assert.equal(resB.exitCode, 0);
    const pidA = Number(outA.join("").trim());
    const pidB = Number(outB.join("").trim());
    assert.ok(Number.isInteger(pidA) && pidA > 0);
    assert.ok(Number.isInteger(pidB) && pidB > 0);
    assert.equal(pgA.hasBackgroundActivity(), true);
    assert.equal(pgB.hasBackgroundActivity(), true);
    assert.deepEqual(bgA, [true]);
    assert.deepEqual(bgB, [true]);

    // Closing session A kills ONLY session A's detached sleep; session B's survives.
    pgA.reapAll();
    await waitProcessGone(pidA);
    assert.equal(pgA.hasBackgroundActivity(), false);
    assert.deepEqual(bgA, [true, false]);
    assert.throws(() => process.kill(pidA, 0), { code: "ESRCH" });
    // Session B's detached sleep is still alive!
    assert.doesNotThrow(() => process.kill(pidB, 0));
    assert.equal(pgB.hasBackgroundActivity(), true);

    // Timeout contract matches Pi's BashOperations (`timeout:<s>`).
    await assert.rejects(
      pgB.operations("call-timeout", "/bin/bash").exec("sleep 5", dir, { onData: () => {}, timeout: 0.1 }),
      /timeout:0\.1/,
    );
  } finally {
    pgA.reapAll();
    pgB.reapAll();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("translation isolation: concurrent worker sessions keep separate language, history, and pendingAsks state", async () => {
  const ctxA = createSessionContext({
    sessionKey: "tx-A",
    cwd: "/tmp",
    agentDir: "/tmp",
    env: { CYPHER_CHAT_ID: "chat-tx-A" },
  });
  const ctxB = createSessionContext({
    sessionKey: "tx-B",
    cwd: "/tmp",
    agentDir: "/tmp",
    env: { CYPHER_CHAT_ID: "chat-tx-B" },
  });

  const makeHost = (sid) => {
    const seenPrompts = [];
    const host = {
      model: { provider: "openai", id: "gpt-5" },
      hasUI: true,
      live: false,
      sessionId: () => sid,
      notify() {},
      status() {},
      appendEntry() {},
      models: {
        find: (provider, id) => ({ provider, id, api: "openai", reasoning: false }),
        stream(_model, request) {
          seenPrompts.push(request.systemPrompt);
          const content = request.messages[0]?.content ?? "";
          const reply = content.includes("你好世界")
            ? "Hello world"
            : content.includes("Bonjour")
              ? "Good day"
              : content.includes("Answer A")
                ? "回答A"
                : "Réponse B";
          return {
            async *[Symbol.asyncIterator]() {},
            async result() {
              return { stopReason: "stop", content: [{ type: "text", text: reply }] };
            },
          };
        },
      },
    };
    return { host, seenPrompts };
  };

  const config = {
    sourceLanguage: "auto",
    targetLanguage: "English",
    translateUserMessages: true,
    translateFinalResponses: true,
    translateIntermediateResponses: false,
    translationModel: "openai/gpt-5-mini",
    enabledModels: ["openai/gpt-5"],
    outputMode: "replace",
  };

  const a = makeHost("session-A");
  const b = makeHost("session-B");

  // Session A writes Chinese (learned locally via scriptLanguage -> cmn).
  // Session B writes English (no Chinese learned).
  const aInputDone = deferred();
  const bInputDone = deferred();
  await Promise.all([
    runWithSessionContext(ctxA, async () => {
      await transformInput({ text: "你好世界", source: "interactive" }, a.host, config);
      aInputDone.resolve();
      await bInputDone.promise;
      const outA = await transformFinalMessage(
        { message: { role: "assistant", stopReason: "stop", content: [{ type: "text", text: "Answer A" }] } },
        a.host,
        config,
      );
      assert.equal(outA?.message?.content?.[0]?.text, "回答A");
    }),
    runWithSessionContext(ctxB, async () => {
      await transformInput({ text: "Please check build", source: "interactive" }, b.host, config);
      bInputDone.resolve();
      await aInputDone.promise;
      // Session B never learned Chinese from Session A -> no return language -> untouched!
      const outB = await transformFinalMessage(
        { message: { role: "assistant", stopReason: "stop", content: [{ type: "text", text: "Answer B" }] } },
        b.host,
        config,
      );
      assert.equal(outB, undefined);
    }),
  ]);

  // Verify neither session's translationState object leaked across contexts.
  assert.notEqual(ctxA.translationState, ctxB.translationState);
  await settleSteps({ messages: [] });
  await ctxA.runCloseHooks();
  await ctxB.runCloseHooks();
  assert.equal(typeof translateAsk, "function");
  assert.equal(typeof translateAskResult, "function");
});

test("minimal/locked extension filter: skips unneeded extensions while preserving permission enforcement", () => {
  // Unconstrained session loads everything.
  assert.equal(shouldLoadExtensionPath("/rt/extensions/cypher-subagents.ts", { lockedTools: undefined }), true);
  assert.equal(shouldLoadExtensionPath("/rt/extensions/cypher-permissions.ts", { lockedTools: undefined }), true);
  assert.equal(disabledBuiltinsForSession(false, undefined), undefined);

  // Bot routine without direct tools (`lockedTools = ["list_projects", "memory"]`, `noMcp = true`).
  const routineFilter = { lockedTools: ["list_projects", "memory"], memoryEnabled: true };
  assert.equal(shouldLoadExtensionPath("/rt/extensions/cypher-subagents.ts", routineFilter), false);
  assert.equal(shouldLoadExtensionPath("/rt/extensions/cypher-ask-user.ts", routineFilter), false);
  assert.equal(shouldLoadExtensionPath("/rt/extensions/cypher-goal.ts", routineFilter), false);
  assert.equal(shouldLoadExtensionPath("/rt/extensions/cypher-codemode.ts", routineFilter), false);
  assert.equal(shouldLoadExtensionPath("/rt/npm/node_modules/pi-codex-tools/extensions/index.ts", routineFilter), false);
  assert.equal(shouldLoadExtensionPath("/rt/npm/node_modules/pi-web-search/src/index.ts", routineFilter), false);
  assert.equal(shouldLoadExtensionPath("/support/memory.ts", routineFilter), true);
  assert.equal(shouldLoadExtensionPath("/rt/extensions/cypher-permissions.ts", routineFilter), true);
  assert.deepEqual(disabledBuiltinsForSession(true, routineFilter.lockedTools)?.sort(), [
    "codemode",
    "mcp",
    "tool-search",
  ]);

  // Tool-less pass (`lockedTools = []`): skips permissions & memory too.
  const toollessFilter = { lockedTools: [], memoryEnabled: false };
  assert.equal(shouldLoadExtensionPath("/rt/extensions/cypher-permissions.ts", toollessFilter), false);
  assert.equal(shouldLoadExtensionPath("/support/memory.ts", toollessFilter), false);

  // Computer Use desktop tools (`desktop-tools.ts` / `cypher-desktop-tools.ts`):
  // normal local desktop runs load it; desktop-off, routine-restricted, and toolless runs exclude it.
  for (const extPath of ["/support/cypher-desktop-tools.ts", "/support/desktop-tools.ts"]) {
    assert.equal(
      shouldLoadExtensionPath(extPath, { lockedTools: undefined, desktopControlEnabled: true }),
      true,
      `normal local desktop run loads ${extPath}`,
    );
    assert.equal(
      shouldLoadExtensionPath(extPath, { lockedTools: undefined, desktopControlEnabled: false }),
      false,
      `desktop-off run excludes ${extPath}`,
    );
    assert.equal(
      shouldLoadExtensionPath(extPath, { lockedTools: ["list_projects", "memory"], desktopControlEnabled: true }),
      false,
      `routine-restricted run excludes ${extPath}`,
    );
    assert.equal(
      shouldLoadExtensionPath(extPath, { lockedTools: [], desktopControlEnabled: true }),
      false,
      `toolless run excludes ${extPath}`,
    );
    assert.equal(
      shouldLoadExtensionPath(extPath, { lockedTools: ["read", "desktop_screenshot"], desktopControlEnabled: true }),
      true,
      `explicit allowlist with desktop tool + enabled loads ${extPath}`,
    );
    assert.equal(
      shouldLoadExtensionPath(extPath, { lockedTools: ["read", "desktop_screenshot"], desktopControlEnabled: false }),
      false,
      `explicit allowlist with desktop tool but disabled excludes ${extPath}`,
    );
    assert.equal(
      shouldLoadExtensionPath(extPath, { lockedTools: ["desktop_run"], desktopControlEnabled: true }),
      true,
      `Mode B desktop_run allowlist loads ${extPath}`,
    );
  }
});

test("session-context: isolates CYPHER_DESKTOP_CONTROL and CYPHER_DESKTOP_IMAGE_WINDOW per session", () => {
  const prev = process.env.CYPHER_DESKTOP_CONTROL;
  const prevWin = process.env.CYPHER_DESKTOP_IMAGE_WINDOW;
  process.env.CYPHER_DESKTOP_CONTROL = "1";
  process.env.CYPHER_DESKTOP_IMAGE_WINDOW = "5";
  try {
    const localDesktop = createSessionContext({
      sessionKey: "desktop-on",
      cwd: "/tmp/a",
      agentDir: "/tmp/agent",
      env: { CYPHER_CHAT_ID: "chat-local", CYPHER_DESKTOP_CONTROL: "1", CYPHER_DESKTOP_GRANT: "invalid" },
      desktopGrant: "mock-private",
    });
    const delegatedRun = createSessionContext({
      sessionKey: "desktop-run",
      cwd: "/tmp/c",
      agentDir: "/tmp/agent",
      env: { CYPHER_CHAT_ID: "chat-run", CYPHER_DESKTOP_CONTROL: "run" },
    });
    const subRunner = createSessionContext({
      sessionKey: "desktop-sub",
      cwd: "/tmp/d",
      agentDir: "/tmp/agent",
      env: {
        CYPHER_CHAT_ID: "chat-parent",
        CYPHER_DESKTOP_CONTROL: "1",
        CYPHER_DESKTOP_IMAGE_WINDOW: "2",
      },
    });
    const remoteOrOff = createSessionContext({
      sessionKey: "desktop-off",
      cwd: "/tmp/b",
      agentDir: "/tmp/agent",
      env: { CYPHER_CHAT_ID: "chat-remote" },
    });
    assert.equal(localDesktop.desktopControlEnabled, true);
    assert.equal(localDesktop.desktopGrant, "mock-private");
    assert.equal(localDesktop.env.CYPHER_DESKTOP_GRANT, undefined);
    assert.equal(localDesktop.sessionEnvOverlay.CYPHER_DESKTOP_GRANT, undefined);
    assert.equal(remoteOrOff.desktopGrant, undefined);
    assert.equal(localDesktop.desktopControlMode, "direct");
    assert.equal(localDesktop.desktopImageWindow, undefined);
    assert.equal(localDesktop.env.CYPHER_DESKTOP_CONTROL, "1");
    assert.equal(delegatedRun.desktopControlEnabled, true);
    assert.equal(delegatedRun.desktopControlMode, "run");
    assert.equal(delegatedRun.desktopImageWindow, undefined);
    assert.equal(subRunner.desktopControlEnabled, true);
    assert.equal(subRunner.desktopControlMode, "direct");
    assert.equal(subRunner.desktopImageWindow, 2);
    assert.equal(remoteOrOff.desktopControlEnabled, false);
    assert.equal(remoteOrOff.desktopControlMode, undefined);
    assert.equal(remoteOrOff.desktopImageWindow, undefined);
    assert.equal(remoteOrOff.env.CYPHER_DESKTOP_CONTROL, undefined);
    assert.equal(remoteOrOff.env.CYPHER_DESKTOP_IMAGE_WINDOW, undefined);
  } finally {
    if (prev === undefined) delete process.env.CYPHER_DESKTOP_CONTROL;
    else process.env.CYPHER_DESKTOP_CONTROL = prev;
    if (prevWin === undefined) delete process.env.CYPHER_DESKTOP_IMAGE_WINDOW;
    else process.env.CYPHER_DESKTOP_IMAGE_WINDOW = prevWin;
  }
});
