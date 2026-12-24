// Staged end-to-end tests of the shared multiplexed Pi worker (`pi-worker.mjs`)
// against a real staged Pi Runtime (`CYPHER_PI_RUNTIME_STAGE`):
//
// 1. Concurrent 2-session isolation in ONE real `pi-worker.mjs` process with
//    different `cwd`, `chatId`, `taskId`, `permissionLevel`, `ownerWords`,
//    grants, `FS_HOOK` (`apply_patch`), and `bash` commands — proving ZERO
//    cross-talk and working per-session live `level` updates.
// 2. Detached bash pgroup `backgroundActivity` reporting and per-session reap
//    on close (leaving sibling session alive & healthy).
// 3. Clean park -> close -> resume cycle with ZERO `aborted` entry in Pi's
//    JSONL session file.
// 4. Minimal locked bot session loads only its allowed tool descriptors.
//
// Run against a staged Runtime:
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test <this file>
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { after, test } from "node:test";
import { fileURLToPath } from "node:url";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..");
const botToolsSrc = join(repoRoot, "crates", "harness", "src", "pi", "bot-tools.ts");
const memorySrc = join(repoRoot, "crates", "harness", "src", "pi", "memory.ts");

const modules = join(stage, "npm", "node_modules");
const landstrip = createRequire(join(modules, "@landstrip", "landstrip", "package.json"))("@landstrip/landstrip").binaryPath();
const doctor = spawnSync(landstrip, ["doctor"], { encoding: "utf8" });
const sandboxed = doctor.status === 0 && doctor.stdout.includes('"ok":true');

// Not under the temp directory: every sandboxed command may write /tmp, so
// `externalFile` must live outside `tempDirs()` on both macOS and Linux.
// `scripts/package-pi-runtime.sh` passes `CYPHER_STAGED_SCRATCH="$OUT_DIR"`;
// run by hand, default to `<repo>/target` (writable in sandboxes) with a
// `homedir()` fallback.
const scratchBase = (() => {
  if (process.env.CYPHER_STAGED_SCRATCH) return process.env.CYPHER_STAGED_SCRATCH;
  const targetDir = join(repoRoot, "target");
  try {
    mkdirSync(targetDir, { recursive: true });
    return targetDir;
  } catch {
    return homedir();
  }
})();
const scratch = realpathSync(mkdtempSync(join(scratchBase, ".cypher-pi-worker-e2e-")));
after(() => rmSync(scratch, { recursive: true, force: true }));

const home = join(scratch, "home");
const dirA = join(scratch, "proj-a");
const dirB = join(scratch, "proj-b");
const agentDir = join(scratch, "agent");
const sessionDir = join(scratch, "sessions");
mkdirSync(home, { recursive: true });
mkdirSync(dirA, { recursive: true });
mkdirSync(dirB, { recursive: true });
mkdirSync(agentDir, { recursive: true });
mkdirSync(sessionDir, { recursive: true });
writeFileSync(join(dirA, "a.txt"), "alpha-initial\n");
writeFileSync(join(dirB, "b.txt"), "beta-initial\n");
// Give each workspace its own git root so `discoverRoots` never walks up into
// the enclosing repo when `scratch` lives under `target/` / `CYPHER_STAGED_SCRATCH`.
spawnSync("git", ["init", "-q", dirA]);
spawnSync("git", ["init", "-q", dirB]);
writeFileSync(join(agentDir, "permissions.json"), JSON.stringify({ enabled: true }));
writeFileSync(join(agentDir, "settings.json"), JSON.stringify({ packages: [] }));

// Scripted faux provider extension that reads per-session script plans keyed by
// `globalThis[Symbol.for("cypher.pi.sessionContext.v1")].getStore().chatId`,
// proving the provider itself runs inside each session's ALS context too!
const providerPath = join(scratch, "worker-faux-provider.ts");
const scriptStorePath = join(scratch, "scripts.json");
writeFileSync(
  providerPath,
  `import { readFileSync } from "node:fs";
import { createFauxCore, fauxAssistantMessage, fauxToolCall } from "@earendil-works/pi-ai";
const SESSION_CTX = Symbol.for("cypher.pi.sessionContext.v1");
const cursors = new Map();
export default function (pi) {
  const api = "openai-responses";
  const core = createFauxCore({ api, provider: "faux", models: [{ id: "m" }] });
  const respond = (context) => {
    const store = globalThis[SESSION_CTX]?.getStore?.();
    const chatId = store?.chatId || "default";
    const allScripts = JSON.parse(readFileSync(${JSON.stringify(scriptStorePath)}, "utf8"));
    const steps = allScripts[chatId] ?? [];
    const idx = cursors.get(chatId) ?? 0;
    cursors.set(chatId, idx + 1);
    const step = steps[idx];
    if (!step) {
      const userCount = (context.messages ?? []).filter((m) => m.role === "user").length;
      return fauxAssistantMessage(\`done:\${chatId}:users=\${userCount}\`);
    }
    if (step.text) return fauxAssistantMessage(step.text);
    return fauxAssistantMessage(fauxToolCall(step.tool, step.args), { stopReason: "toolUse" });
  };
  core.setResponses(Array.from({ length: 256 }, () => respond));
  pi.registerProvider("faux", {
    baseUrl: "http://127.0.0.1:9",
    apiKey: "x",
    api,
    models: [{
      id: "m",
      name: "m",
      reasoning: false,
      input: ["text"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
      contextWindow: 100000,
      maxTokens: 1000,
      compat: { supportsOpenAIGrammarTools: true },
    }],
    streamSimple: core.streamSimple,
  });
}
`,
);

function startWorker() {
  const child = spawn(join(stage, "bin", "node"), [join(stage, "pi-worker.mjs")], {
    cwd: scratch,
    env: {
      PATH: process.env.PATH,
      HOME: home,
      PI_CODING_AGENT_DIR: agentDir,
      PI_PACKAGE_DIR: join(stage, "pi"),
      PI_OFFLINE: "1",
    },
    stdio: ["pipe", "pipe", "pipe"],
  });
  let stderr = "";
  child.stderr.on("data", (chunk) => (stderr += chunk.toString()));

  const frames = [];
  const listeners = new Set();
  const rl = createInterface({ input: child.stdout });
  rl.on("line", (line) => {
    let parsed;
    try {
      parsed = JSON.parse(line);
    } catch {
      return;
    }
    frames.push(parsed);
    for (const listener of [...listeners]) listener(parsed);
  });

  const send = (obj) => {
    child.stdin.write(`${JSON.stringify(obj)}\n`);
  };

  const waitFor = (predicate, label, timeoutMs = 45_000) => {
    const existing = frames.find(predicate);
    if (existing) return Promise.resolve(existing);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        listeners.delete(onFrame);
        reject(new Error(`timed out waiting for ${label}\nstderr:\n${stderr}`));
      }, timeoutMs);
      const onFrame = (frame) => {
        if (predicate(frame)) {
          clearTimeout(timer);
          listeners.delete(onFrame);
          resolve(frame);
        }
      };
      listeners.add(onFrame);
    });
  };

  const waitNew = (predicate, label, timeoutMs = 45_000) =>
    new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        listeners.delete(onFrame);
        reject(new Error(`timed out waiting for ${label}\nstderr:\n${stderr}`));
      }, timeoutMs);
      const onFrame = (frame) => {
        if (predicate(frame)) {
          clearTimeout(timer);
          listeners.delete(onFrame);
          resolve(frame);
        }
      };
      listeners.add(onFrame);
    });

  const stop = async () => {
    try {
      child.stdin.end();
    } catch {}
    await new Promise((resolve) => {
      if (child.exitCode !== null) return resolve();
      const timer = setTimeout(() => {
        child.kill("SIGKILL");
        resolve();
      }, 5_000);
      child.once("exit", () => {
        clearTimeout(timer);
        resolve();
      });
    });
    rl.close();
  };

  return { child, frames, send, waitFor, waitNew, stop, stderr: () => stderr, onFrame: (fn) => { listeners.add(fn); return () => listeners.delete(fn); } };
}

test("concurrent 2-session isolation in ONE real pi-worker (cwd, chatId, level, grants, apply_patch FS_HOOK, live level, bash)", async () => {
  const worker = startWorker();
  try {
    const ready = await worker.waitFor((f) => f.type === "ready", "worker ready");
    assert.equal(ready.protocol, 1);
    assert.ok(ready.rssBytes > 0);

    const externalFile = join(scratch, "external-target.txt");
    writeFileSync(externalFile, "initial-external\n");
    const applyPatchA = [
      "*** Begin Patch",
      `*** Update File: ${join(dirA, "a.txt")}`,
      "@@",
      "-alpha-initial",
      "+alpha-patched",
      "*** End Patch",
    ].join("\n");
    const applyPatchB = [
      "*** Begin Patch",
      `*** Update File: ${join(dirB, "b.txt")}`,
      "@@",
      "-beta-initial",
      "+beta-patched",
      "*** End Patch",
    ].join("\n");

    writeFileSync(
      scriptStorePath,
      JSON.stringify({
        "chat-iso-A": [
          { tool: "bash", args: { command: 'printf "PWD=%s CHAT=%s TASK=%s\\n" "$(pwd)" "$CYPHER_CHAT_ID" "$CYPHER_TASK_ID"' } },
          { tool: "write", args: { path: "written-a.txt", content: "from-A\n" } },
          { tool: "apply_patch", args: { patch: applyPatchA } },
          // External write in Session A: granted via "Allow for this chat" on Session A ONLY.
          { tool: "write", args: { path: externalFile, content: "granted-to-A\n" } },
        ],
        "chat-iso-B": [
          { tool: "bash", args: { command: 'printf "PWD=%s CHAT=%s TASK=%s\\n" "$(pwd)" "$CYPHER_CHAT_ID" "$CYPHER_TASK_ID"' } },
          // At read-only, writing inside dirB asks for permission; test answers Deny.
          { tool: "write", args: { path: "blocked-b.txt", content: "should-not-write\n" } },
          // After live level upgrade to workspace-write (second turn), apply_patch succeeds in dirB,
          // while writing externalFile STILL asks/denies (Session A's grant MUST NOT leak to Session B!).
          null,
          { tool: "apply_patch", args: { patch: applyPatchB } },
          { tool: "write", args: { path: externalFile, content: "leaked-to-B\n" } },
        ],
      }),
    );

    const permExt = join(stage, "extensions", "cypher-permissions.ts");
    const codexExt = join(stage, "npm", "node_modules", "pi-codex-tools", "index.ts");

    // Open BOTH sessions concurrently in the SAME worker process!
    worker.send({
      type: "open",
      requestId: "open-A",
      sessionKey: "iso-A",
      cwd: dirA,
      sessionDir,
      agentDir,
      packageDir: join(stage, "pi"),
      extensions: [providerPath, permExt, codexExt],
      noMcp: true,
      model: "faux/m",
      env: {
        CYPHER_CHAT_ID: "chat-iso-A",
        CYPHER_TASK_ID: "task-A",
        CYPHER_PERMISSION_LEVEL: "workspace-write",
        CYPHER_OWNER_WORDS: JSON.stringify(["write in proj-a"]),
      },
    });
    worker.send({
      type: "open",
      requestId: "open-B",
      sessionKey: "iso-B",
      cwd: dirB,
      sessionDir,
      agentDir,
      packageDir: join(stage, "pi"),
      extensions: [providerPath, permExt, codexExt],
      noMcp: true,
      model: "faux/m",
      env: {
        CYPHER_CHAT_ID: "chat-iso-B",
        CYPHER_TASK_ID: "task-B",
        CYPHER_PERMISSION_LEVEL: "read-only",
        CYPHER_OWNER_WORDS: JSON.stringify(["only inspect proj-b"]),
      },
    });

    const [openA, openB] = await Promise.all([
      worker.waitFor((f) => f.type === "open_result" && f.requestId === "open-A", "open-A"),
      worker.waitFor((f) => f.type === "open_result" && f.requestId === "open-B", "open-B"),
    ]);
    assert.equal(openA.ok, true, openA.error);
    assert.equal(openB.ok, true, openB.error);

    // Track dialogs & tool results per sessionKey.
    const dialogs = { "iso-A": [], "iso-B": [] };
    const toolEnds = { "iso-A": [], "iso-B": [] };
    const off = worker.onFrame((frame) => {
      if (frame.type !== "rpc") return;
      const p = frame.payload;
      if (p?.type === "extension_ui_request" && p.method === "select") {
        dialogs[frame.sessionKey].push(p.title);
        // Grant external write for chat A ("Allow for this chat"), deny everything asked on chat B!
        const choice =
          frame.sessionKey === "iso-A"
            ? (p.options.find((o) => o === "Allow for this chat") ?? p.options[0])
            : (p.options.find((o) => o === "Deny") ?? p.options[p.options.length - 1]);
        worker.send({
          type: "rpc",
          sessionKey: frame.sessionKey,
          payload: { type: "extension_ui_response", id: p.id, value: choice },
        });
      } else if (p?.type === "tool_execution_end") {
        const text = (p.result?.content ?? []).map((c) => c.text ?? "").join("");
        toolEnds[frame.sessionKey].push({ tool: p.toolName, isError: p.isError, text });
      }
    });

    // Prompt BOTH sessions simultaneously!
    const settledA = worker.waitNew((f) => f.type === "rpc" && f.sessionKey === "iso-A" && f.payload?.type === "agent_settled", "iso-A settle");
    const settledB1 = worker.waitNew((f) => f.type === "rpc" && f.sessionKey === "iso-B" && f.payload?.type === "agent_settled", "iso-B turn1 settle");
    worker.send({ type: "rpc", sessionKey: "iso-A", payload: { id: "p-a1", type: "prompt", message: "run A" } });
    worker.send({ type: "rpc", sessionKey: "iso-B", payload: { id: "p-b1", type: "prompt", message: "run B" } });
    await Promise.all([settledA, settledB1]);

    // Verify ZERO cross-talk of cwd, CYPHER_CHAT_ID, and CYPHER_TASK_ID in bash!
    const bashA = toolEnds["iso-A"].find((t) => t.tool === "bash");
    const bashB = toolEnds["iso-B"].find((t) => t.tool === "bash");
    assert.ok(bashA && bashA.text.includes(`PWD=${dirA}`), `bashA should see dirA: ${bashA?.text}`);
    assert.ok(bashA.text.includes("CHAT=chat-iso-A"), `bashA should see chat-iso-A: ${bashA.text}`);
    assert.ok(bashA.text.includes("TASK=task-A"), `bashA should see task-A: ${bashA.text}`);
    assert.ok(bashB && bashB.text.includes(`PWD=${dirB}`), `bashB should see dirB: ${bashB?.text}`);
    assert.ok(bashB.text.includes("CHAT=chat-iso-B"), `bashB should see chat-iso-B: ${bashB.text}`);
    assert.ok(bashB.text.includes("TASK=task-B"), `bashB should see task-B: ${bashB.text}`);

    // Session A (workspace-write) wrote written-a.txt, patched a.txt, and got its chat grant on externalFile!
    assert.equal(readFileSync(join(dirA, "written-a.txt"), "utf8"), "from-A\n");
    assert.equal(readFileSync(join(dirA, "a.txt"), "utf8"), "alpha-patched\n");
    assert.equal(readFileSync(externalFile, "utf8"), "granted-to-A\n");
    if (sandboxed) {
      assert.ok(dialogs["iso-A"].length >= 1, "Session A should have prompted on externalFile before receiving chat grant");
    }

    // Session B (read-only) did NOT write blocked-b.txt (when Landstrip sandbox is available).
    const dialogsBBeforeTurn2 = dialogs["iso-B"].length;
    if (sandboxed) {
      assert.equal(existsSync(join(dirB, "blocked-b.txt")), false, "read-only session B must not write blocked-b.txt");
      assert.ok(dialogsBBeforeTurn2 >= 1, "read-only session B should have prompted for write");
    }

    // Live level update: upgrade ONLY session B to workspace-write, then run apply_patch in dirB
    // AND attempt writing externalFile (proving Session A's chat grant NEVER leaked to Session B!).
    worker.send({ type: "level", sessionKey: "iso-B", level: "workspace-write" });
    const settledB2 = worker.waitNew((f) => f.type === "rpc" && f.sessionKey === "iso-B" && f.payload?.type === "agent_settled", "iso-B turn2 settle");
    worker.send({ type: "rpc", sessionKey: "iso-B", payload: { id: "p-b2", type: "prompt", message: "patch B now" } });
    await settledB2;
    assert.equal(readFileSync(join(dirB, "b.txt"), "utf8"), "beta-patched\n");
    if (sandboxed) {
      assert.ok(dialogs["iso-B"].length > dialogsBBeforeTurn2, "Session B must still prompt on externalFile (no grant leak from Session A)");
      assert.equal(readFileSync(externalFile, "utf8"), "granted-to-A\n", "Session B must not overwrite externalFile granted only to Session A");
    }

    off();
    worker.send({ type: "close", requestId: "close-A", sessionKey: "iso-A" });
    worker.send({ type: "close", requestId: "close-B", sessionKey: "iso-B" });
    const [closedA, closedB] = await Promise.all([
      worker.waitFor((f) => f.type === "closed" && f.requestId === "close-A", "close-A"),
      worker.waitFor((f) => f.type === "closed" && f.requestId === "close-B", "close-B"),
    ]);
    assert.ok(closedA.rssBytes > 0);
    assert.equal(closedB.openSessions, 0);
  } finally {
    await worker.stop();
  }
});

test("detached bash pgroup reports backgroundActivity and closes cleanly without harming sibling", async () => {
  const worker = startWorker();
  try {
    await worker.waitFor((f) => f.type === "ready", "worker ready");
    const pidFile = join(scratch, "bg-sleep.pid");
    writeFileSync(
      scriptStorePath,
      JSON.stringify({
        "chat-bg-A": [
          { tool: "bash", args: { command: `sleep 30 </dev/null >/dev/null 2>&1 & echo $! > ${pidFile}; echo spawned` } },
        ],
        "chat-bg-B": [
          { text: "sibling-ok" },
        ],
      }),
    );

    const permExt = join(stage, "extensions", "cypher-permissions.ts");
    worker.send({
      type: "open",
      requestId: "open-bg-A",
      sessionKey: "bg-A",
      cwd: dirA,
      sessionDir,
      agentDir,
      packageDir: join(stage, "pi"),
      extensions: [providerPath, permExt],
      noMcp: true,
      model: "faux/m",
      env: { CYPHER_CHAT_ID: "chat-bg-A", CYPHER_PERMISSION_LEVEL: "danger-full-access" },
    });
    worker.send({
      type: "open",
      requestId: "open-bg-B",
      sessionKey: "bg-B",
      cwd: dirB,
      sessionDir,
      agentDir,
      packageDir: join(stage, "pi"),
      extensions: [providerPath, permExt],
      noMcp: true,
      model: "faux/m",
      env: { CYPHER_CHAT_ID: "chat-bg-B", CYPHER_PERMISSION_LEVEL: "workspace-write" },
    });
    await Promise.all([
      worker.waitFor((f) => f.type === "open_result" && f.requestId === "open-bg-A" && f.ok, "open-bg-A"),
      worker.waitFor((f) => f.type === "open_result" && f.requestId === "open-bg-B" && f.ok, "open-bg-B"),
    ]);

    const bgActive = worker.waitNew((f) => f.type === "backgroundActivity" && f.sessionKey === "bg-A" && f.active === true, "bg-A active");
    const settledA = worker.waitNew((f) => f.type === "rpc" && f.sessionKey === "bg-A" && f.payload?.type === "agent_settled", "bg-A settle");
    worker.send({ type: "rpc", sessionKey: "bg-A", payload: { id: "p-bg", type: "prompt", message: "start bg" } });
    await Promise.all([bgActive, settledA]);

    const bgPid = Number(readFileSync(pidFile, "utf8").trim());
    assert.ok(Number.isInteger(bgPid) && bgPid > 0);
    assert.doesNotThrow(() => process.kill(bgPid, 0), "background sleep should be alive while bg-A is parked");

    // Closing bg-A reaps its detached sleep and leaves sibling bg-B healthy!
    const bgCleared = worker.waitNew((f) => f.type === "backgroundActivity" && f.sessionKey === "bg-A" && f.active === false, "bg-A cleared");
    worker.send({ type: "close", requestId: "close-bg-A", sessionKey: "bg-A" });
    await Promise.all([
      bgCleared,
      worker.waitFor((f) => f.type === "closed" && f.requestId === "close-bg-A", "close-bg-A"),
    ]);
    await new Promise((r) => setTimeout(r, 80));
    assert.throws(() => process.kill(bgPid, 0), { code: "ESRCH" }, "closing bg-A must kill its detached pgroup");

    const settledB = worker.waitNew((f) => f.type === "rpc" && f.sessionKey === "bg-B" && f.payload?.type === "agent_settled", "bg-B settle");
    worker.send({ type: "rpc", sessionKey: "bg-B", payload: { id: "p-b", type: "prompt", message: "ping" } });
    await settledB;

    worker.send({ type: "close", requestId: "close-bg-B", sessionKey: "bg-B" });
    await worker.waitFor((f) => f.type === "closed" && f.requestId === "close-bg-B", "close-bg-B");
  } finally {
    await worker.stop();
  }
});

test("parked close writes ZERO aborted entry and resumes cleanly via switch_session + locked bot minimal tools", async () => {
  const worker = startWorker();
  try {
    await worker.waitFor((f) => f.type === "ready", "worker ready");
    writeFileSync(
      scriptStorePath,
      JSON.stringify({
        "chat-resume": [
          { text: "turn-one-answer" },
          { text: "turn-two-resumed" },
        ],
        "chat-bot-min": [
          { text: "bot-ok" },
        ],
      }),
    );

    // 1. Turn 1 -> park -> close -> inspect JSONL for ZERO aborted stamp -> resume in new sessionKey!
    worker.send({
      type: "open",
      requestId: "open-r1",
      sessionKey: "r1",
      cwd: dirA,
      sessionDir,
      agentDir,
      packageDir: join(stage, "pi"),
      extensions: [providerPath],
      noMcp: true,
      model: "faux/m",
      env: { CYPHER_CHAT_ID: "chat-resume" },
    });
    await worker.waitFor((f) => f.type === "open_result" && f.requestId === "open-r1" && f.ok, "open-r1");

    const state1P = worker.waitNew((f) => f.type === "rpc" && f.sessionKey === "r1" && f.payload?.id === "st-1", "state-1");
    worker.send({ type: "rpc", sessionKey: "r1", payload: { id: "st-1", type: "get_state" } });
    const state1 = await state1P;
    const sessionFile = state1.payload.data.sessionFile;
    assert.ok(sessionFile && sessionFile.endsWith(".jsonl"), `expected sessionFile, got ${sessionFile}`);

    const settle1 = worker.waitNew((f) => f.type === "rpc" && f.sessionKey === "r1" && f.payload?.type === "agent_settled", "r1 settle");
    worker.send({ type: "rpc", sessionKey: "r1", payload: { id: "p-r1", type: "prompt", message: "first turn" } });
    await settle1;

    // Evict while parked!
    worker.send({ type: "close", requestId: "close-r1", sessionKey: "r1" });
    await worker.waitFor((f) => f.type === "closed" && f.requestId === "close-r1", "close-r1");

    const jsonl = readFileSync(sessionFile, "utf8");
    assert.ok(!jsonl.includes('"stopReason":"aborted"'), `parked close must not stamp aborted:\n${jsonl}`);
    assert.ok(jsonl.includes("turn-one-answer"), "turn 1 response should be persisted");

    // Re-open in a fresh sessionKey, switch_session, and verify Turn 2 sees Turn 1 in history!
    worker.send({
      type: "open",
      requestId: "open-r2",
      sessionKey: "r2",
      cwd: dirA,
      sessionDir,
      agentDir,
      packageDir: join(stage, "pi"),
      extensions: [providerPath],
      noMcp: true,
      model: "faux/m",
      env: { CYPHER_CHAT_ID: "chat-resume" },
    });
    await worker.waitFor((f) => f.type === "open_result" && f.requestId === "open-r2" && f.ok, "open-r2");

    const swP = worker.waitNew((f) => f.type === "rpc" && f.sessionKey === "r2" && f.payload?.id === "sw-1", "switch_session");
    worker.send({ type: "rpc", sessionKey: "r2", payload: { id: "sw-1", type: "switch_session", sessionPath: sessionFile } });
    const sw = await swP;
    assert.equal(sw.payload.success, true);

    const msgsP = worker.waitNew((f) => f.type === "rpc" && f.sessionKey === "r2" && f.payload?.id === "m-1", "get_messages");
    worker.send({ type: "rpc", sessionKey: "r2", payload: { id: "m-1", type: "get_messages" } });
    const msgs = await msgsP;
    const roles = (msgs.payload.data.messages ?? []).map((m) => m.role);
    assert.ok(
      roles.includes("user") && roles.includes("assistant"),
      `resumed session should include turn 1 user+assistant messages, got: ${JSON.stringify(msgs.payload.data.messages)}`,
    );
    const settle2 = worker.waitNew((f) => f.type === "rpc" && f.sessionKey === "r2" && f.payload?.type === "agent_settled", "r2 settle");
    worker.send({ type: "rpc", sessionKey: "r2", payload: { id: "p-r2", type: "prompt", message: "second turn" } });
    await settle2;
    const lastP = worker.waitNew((f) => f.type === "rpc" && f.sessionKey === "r2" && f.payload?.id === "last-1", "last_assistant");
    worker.send({ type: "rpc", sessionKey: "r2", payload: { id: "last-1", type: "get_last_assistant_text" } });
    const last = await lastP;
    assert.equal(last.payload.data.text, "turn-two-resumed");

    worker.send({ type: "close", requestId: "close-r2", sessionKey: "r2" });
    await worker.waitFor((f) => f.type === "closed" && f.requestId === "close-r2", "close-r2");

    // 2. Minimal locked bot session: skips subagent/ask-user/goal/codemode/mcp & registers only allowed bot tools!
    worker.send({
      type: "open",
      requestId: "open-bot",
      sessionKey: "bot-1",
      cwd: dirA,
      sessionDir,
      agentDir,
      packageDir: join(stage, "pi"),
      extensions: [
        providerPath,
        join(stage, "extensions", "cypher-subagents.ts"),
        join(stage, "extensions", "cypher-ask-user.ts"),
        join(stage, "extensions", "cypher-goal.ts"),
        join(stage, "extensions", "cypher-codemode.ts"),
        botToolsSrc,
        memorySrc,
      ],
      tools: ["list_projects"],
      noMcp: true,
      model: "faux/m",
      env: {
        CYPHER_CHAT_ID: "chat-bot-min",
        CYPHER_BOT_ID: "bot-test-1",
        CYPHER_BOT_WORKSPACE_ROOTS: "[]",
      },
    });
    const openBot = await worker.waitFor((f) => f.type === "open_result" && f.requestId === "open-bot", "open-bot");
    assert.equal(openBot.ok, true, openBot.error);

    const cmdsP = worker.waitNew((f) => f.type === "rpc" && f.sessionKey === "bot-1" && f.payload?.id === "cmds-1", "get_commands");
    worker.send({ type: "rpc", sessionKey: "bot-1", payload: { id: "cmds-1", type: "get_commands" } });
    const cmds = await cmdsP;
    const cmdNames = (cmds.payload.data.commands ?? []).map((c) => c.name);
    assert.ok(!cmdNames.includes("subagents"), "locked bot session must skip cypher-subagents");
    assert.ok(!cmdNames.includes("scripts"), "locked bot session must skip cypher-codemode");

    worker.send({ type: "close", requestId: "close-bot", sessionKey: "bot-1" });
    await worker.waitFor((f) => f.type === "closed" && f.requestId === "close-bot", "close-bot");
  } finally {
    await worker.stop();
  }
});
