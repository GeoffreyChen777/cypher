import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import {
  formatElapsed,
  isProcessAlive,
  lastNonEmptyLine,
  truncateOutput,
  validateWaitParams,
  waitTool,
} from "./wait.ts";

function stubChat({
  cwd = process.cwd(),
  enforcing = false,
  floorOnly = false,
  decideOk = true,
  decideOutside = undefined,
  decideReason = "Permission denied",
  authorizeOk = true,
  authorizeReason = "Sensitive file denied",
  predecided,
} = {}) {
  const calls = { decide: 0, authorize: 0, fullAccess: 0, begin: 0, end: 0 };
  const perms = {
    enforcing,
    floorOnly,
    processMarker: { name: "CYPHER_TEST_MARKER", value: "1" },
    config: { envScrub: [] },
    status: { binary: "/usr/bin/true", available: true },
    audit: { write() {} },
    async syncLevel() {},
    setTurn() {},
    checkCommand() {
      calls.decide++;
      if (!decideOk) return { kind: "deny", reason: decideReason };
      if (decideOutside) return { kind: "outside", rules: [{ match: ["echo"], label: decideOutside }], tier: "rule", inspected: false };
      return { kind: "sandbox" };
    },
    async gateLine() {
      return undefined;
    },
    async fullAccessCommand() {
      calls.fullAccess++;
      return decideOk ? { ok: true } : { ok: false, reason: decideReason };
    },
    async fullAccessFiles() {
      calls.fullAccess++;
      return authorizeOk ? { ok: true } : { ok: false, reason: authorizeReason };
    },
    async authorize() {
      calls.authorize++;
      return authorizeOk
        ? { ok: true, approved: undefined, record: { outcome: "allowed", scope: "once" } }
        : { ok: false, reason: authorizeReason };
    },
    async proxyPort() {
      return undefined;
    },
    async compile() {
      return { policy: { network: {}, filesystem: { denyRead: [] } } };
    },
    proxyEnv() {
      return {};
    },
    beginCommand() {
      calls.begin++;
    },
    endCommand() {
      calls.end++;
    },
    denialHint() {
      return "Sandbox blocked this command.";
    },
  };
  return {
    calls,
    chat: {
      cwd,
      permissions: () => perms,
      request: (_signal, toolCallId) => ({ toolCallId, cwd }),
      branch: () => [],
      shell: () => ({ shell: "/bin/sh" }),
      ...(predecided ? { predecided } : {}),
    },
  };
}

test("wait validation rejects missing, conflicting, out-of-range, and invalid regex params", () => {
  assert.equal(validateWaitParams({}).ok, false);
  assert.equal(validateWaitParams({ label: "  " }).ok, false);
  assert.equal(validateWaitParams({ label: "ci" }).ok, false);
  assert.equal(validateWaitParams({ label: "ci", command: "true", pid: 123 }).ok, false);
  assert.equal(validateWaitParams({ label: "ci", command: "true", log_path: "/tmp/a.log" }).ok, false);
  assert.equal(validateWaitParams({ label: "ci", command: "true", until: "output_match" }).ok, false);
  assert.equal(validateWaitParams({ label: "ci", command: "true", until: "output_match", match: "[unclosed" }).ok, false);
  assert.equal(validateWaitParams({ label: "ci", command: "true", until: "exit_zero", match: "foo" }).ok, false);
  assert.equal(validateWaitParams({ label: "ci", command: "true", interval: 1 }).ok, false);
  assert.equal(validateWaitParams({ label: "ci", command: "true", interval: 301 }).ok, false);
  assert.equal(validateWaitParams({ label: "ci", command: "true", timeout: 4 }).ok, false);
  assert.equal(validateWaitParams({ label: "ci", command: "true", timeout: 7201 }).ok, false);
  assert.equal(validateWaitParams({ label: "ci", pid: 0 }).ok, false);
  assert.equal(validateWaitParams({ label: "ci", pid: 1.5 }).ok, false);
  assert.equal(validateWaitParams({ label: "ci", pid: 42, until: "exit_zero" }).ok, false);
  assert.equal(validateWaitParams({ label: "ci", pid: 42, escalate: { label: "x", reason: "y" } }).ok, false);
  assert.equal(validateWaitParams({ label: "ci", pid: 42, match: "READY" }).ok, false, "pid match requires log_path");
  assert.equal(validateWaitParams({ label: "ci", pid: 42, log_path: "a.log", match: "[bad" }).ok, false);
  assert.equal(validateWaitParams({ label: "delay", duration: 0 }).ok, false);
  assert.equal(validateWaitParams({ label: "delay", duration: 7201 }).ok, false);
  assert.equal(validateWaitParams({ label: "delay", duration: 10, command: "true" }).ok, false);
  assert.equal(validateWaitParams({ label: "delay", duration: 10, pid: 42 }).ok, false);
  assert.equal(validateWaitParams({ label: "delay", duration: 10, timeout: 60 }).ok, false);
  assert.equal(validateWaitParams({ label: "delay", duration: 10, match: "x" }).ok, false);

  const okLong = validateWaitParams({ label: "slurm", command: "squeue -j 1", interval: 300, timeout: 7200 });
  assert.equal(okLong.ok, true);
  assert.equal(okLong.intervalMs, 300_000);
  assert.equal(okLong.timeoutMs, 7_200_000);

  const okPidMatch = validateWaitParams({ label: "dev server", pid: 4242, log_path: "dev.log", match: "Listening on" });
  assert.equal(okPidMatch.ok, true);
  assert.equal(okPidMatch.mode, "pid");
  assert.ok(okPidMatch.regex instanceof RegExp);

  const okDuration = validateWaitParams({ label: "cooldown", duration: 30 });
  assert.equal(okDuration.ok, true);
  assert.equal(okDuration.mode, "duration");
  assert.equal(okDuration.durationMs, 30_000);
  assert.equal(formatElapsed(3_665_000), "1h 1m 5s");

  const okCmd = validateWaitParams({ label: "PR #186 CI", command: "gh pr checks 186", until: "output_match", match: "pass" });
  assert.equal(okCmd.ok, true);
  assert.equal(okCmd.mode, "command");
  assert.equal(okCmd.intervalMs, 10_000);
  assert.equal(okCmd.timeoutMs, 600_000);

  const okPid = validateWaitParams({ label: "cargo test", pid: 4242, log_path: "out.log", interval: 5, timeout: 120 });
  assert.equal(okPid.ok, true);
  assert.equal(okPid.mode, "pid");
  assert.equal(okPid.logPath, "out.log");
});

test("formatElapsed, lastNonEmptyLine, and truncateOutput handle edge cases", () => {
  assert.equal(formatElapsed(0), "0s");
  assert.equal(formatElapsed(12_400), "12s");
  assert.equal(formatElapsed(80_000), "1m 20s");
  assert.equal(lastNonEmptyLine("line 1\n  \n  final line  \n\n"), "final line");
  const manyLines = Array.from({ length: 250 }, (_, i) => `line-${i + 1}`).join("\n");
  const truncated = truncateOutput(manyLines);
  assert.equal(truncated.truncated, true);
  assert.ok(truncated.text.includes("line-250"));
  assert.ok(!truncated.text.includes("line-1\n"));
});

test("command mode polls until exit_zero, authorizes once, and streams single-line progress", async () => {
  let attempt = 0;
  let clock = 0;
  const progressUpdates = [];
  const { chat, calls } = stubChat({ enforcing: true, decideOutside: "inspect" });
  const tool = waitTool({
    minIntervalS: 0.01,
    minTimeoutS: 0.1,
    now: () => clock,
    sleep: async (ms) => {
      clock += ms;
      return true;
    },
    runCommand: async () => {
      attempt++;
      clock += 1000;
      if (attempt < 3) return { exitCode: 1, output: `building step ${attempt}\n`, aborted: false };
      return { exitCode: 0, output: "all checks passed\n", aborted: false };
    },
  });

  const result = await tool.handler(
    { label: "PR #186 CI", command: "gh pr checks 186", interval: 5, timeout: 60 },
    {
      toolUseId: "call-1",
      chat,
      progress: (u) => progressUpdates.push(u.content[0].text),
    },
  );

  assert.equal(result.isError, undefined);
  assert.equal(calls.decide, 1, "command permission is checked exactly once before polling");
  assert.equal(result.structuredContent.status, "satisfied");
  assert.equal(result.structuredContent.checks, 3);
  assert.equal(result.structuredContent.exit_code, 0);
  assert.match(result.content[0].text, /Wait satisfied: PR #186 CI/);
  assert.match(result.content[0].text, /all checks passed/);
  assert.ok(progressUpdates.some((line) => line.startsWith("Waiting · PR #186 CI ·") && line.includes("check #2")));
  assert.ok(progressUpdates.some((line) => line.includes("building step 2")));
});

test("command mode supports exit_nonzero, output_match, and output_not_match", async () => {
  const { chat } = stubChat();

  // output_match
  let n = 0;
  const matchTool = waitTool({
    minIntervalS: 0.01,
    minTimeoutS: 0.1,
    sleep: async () => true,
    runCommand: async () => ({ exitCode: 0, output: ++n < 2 ? "status: pending" : "status: READY", aborted: false }),
  });
  const mRes = await matchTool.handler(
    { label: "deploy", command: "check", until: "output_match", match: "READY$", interval: 2, timeout: 30 },
    { toolUseId: "m1", chat },
  );
  assert.equal(mRes.structuredContent.status, "satisfied");
  assert.equal(mRes.structuredContent.checks, 2);

  // output_not_match
  let k = 0;
  const notMatchTool = waitTool({
    minIntervalS: 0.01,
    minTimeoutS: 0.1,
    sleep: async () => true,
    runCommand: async () => ({ exitCode: 0, output: ++k < 2 ? "IN_PROGRESS" : "COMPLETED", aborted: false }),
  });
  const nmRes = await notMatchTool.handler(
    { label: "job", command: "check", until: "output_not_match", match: "IN_PROGRESS", interval: 2, timeout: 30 },
    { toolUseId: "nm1", chat },
  );
  assert.equal(nmRes.structuredContent.status, "satisfied");
  assert.equal(nmRes.structuredContent.checks, 2);

  // exit_nonzero
  let j = 0;
  const nzTool = waitTool({
    minIntervalS: 0.01,
    minTimeoutS: 0.1,
    sleep: async () => true,
    runCommand: async () => ({ exitCode: ++j < 2 ? 0 : 1, output: "gone", aborted: false }),
  });
  const nzRes = await nzTool.handler(
    { label: "port down", command: "nc -z", until: "exit_nonzero", interval: 2, timeout: 30 },
    { toolUseId: "nz1", chat },
  );
  assert.equal(nzRes.structuredContent.status, "satisfied");
  assert.equal(nzRes.structuredContent.exit_code, 1);
});

test("command mode times out cleanly when condition is never met", async () => {
  let clock = 0;
  const { chat } = stubChat();
  const tool = waitTool({
    minIntervalS: 0.01,
    minTimeoutS: 0.1,
    now: () => clock,
    sleep: async (ms) => {
      clock += ms;
      return true;
    },
    runCommand: async () => {
      clock += 2000;
      return { exitCode: 1, output: "still pending", aborted: false };
    },
  });
  const res = await tool.handler(
    { label: "slow build", command: "false", interval: 3, timeout: 10 },
    { toolUseId: "to1", chat },
  );
  assert.equal(res.isError, undefined);
  assert.equal(res.structuredContent.status, "timed_out");
  assert.match(res.content[0].text, /Wait timed out: slow build/);
  assert.match(res.content[0].text, /still pending/);
});

test("command mode respects AbortSignal immediately and kills running subprocess without leftovers", async () => {
  const { chat } = stubChat();
  const ac = new AbortController();
  const readyServer = createServer((socket) => {
    socket.destroy();
    if (!ac.signal.aborted) ac.abort();
  });
  await new Promise((resolvePromise) => readyServer.listen(0, "127.0.0.1", resolvePromise));
  const port = readyServer.address().port;
  try {
    const childCode = `const net = require('net'); const hold = net.createServer().listen(0, '127.0.0.1', () => { const c = net.connect(${port}, '127.0.0.1', () => c.end()); }); process.on('SIGTERM', () => { hold.close(); process.exit(0); });`;
    const command = `${JSON.stringify(process.execPath)} -e ${JSON.stringify(childCode)}`;
    const tool = waitTool({ minIntervalS: 0.05, minTimeoutS: 1 });
    const started = Date.now();
    const res = await tool.handler(
      { label: "long check", command, interval: 2, timeout: 60 },
      { toolUseId: "ab1", chat, signal: ac.signal },
    );
    const elapsed = Date.now() - started;
    assert.equal(res.isError, true);
    assert.match(res.content[0].text, /Wait aborted: long check/);
    assert.ok(elapsed < 5000, `abort should resolve promptly (took ${elapsed}ms)`);
  } finally {
    await new Promise((resolvePromise) => readyServer.close(() => resolvePromise()));
  }
});

test("command mode denies immediately when permission check refuses", async () => {
  const { chat, calls } = stubChat({ enforcing: true, decideOk: false, decideReason: "Blocked by rule" });
  let ran = 0;
  const tool = waitTool({
    runCommand: async () => {
      ran++;
      return { exitCode: 0, output: "", aborted: false };
    },
  });
  const res = await tool.handler(
    { label: "bad cmd", command: "rm -rf /", interval: 2, timeout: 10 },
    { toolUseId: "deny1", chat },
  );
  assert.equal(res.isError, true);
  assert.match(res.content[0].text, /Blocked by rule/);
  assert.equal(calls.decide, 1);
  assert.equal(ran, 0);
});

test("pid mode waits for real child exit and reads authorized log_path tail", async () => {
  const dir = mkdtempSync(join(tmpdir(), "cypher-wait-test-"));
  const logFile = join(dir, "job.log");
  let child;
  try {
    writeFileSync(logFile, "starting...\nstep 1\n");
    child = spawn(
      process.execPath,
      [
        "-e",
        `process.stdin.on('end', () => { require('fs').appendFileSync(${JSON.stringify(logFile)}, 'finished ok\\n'); process.exit(0); }); process.stdin.resume();`,
      ],
      { stdio: ["pipe", "ignore", "ignore"] },
    );
    assert.ok(child.pid && isProcessAlive(child.pid));

    const { chat, calls } = stubChat({ cwd: dir, enforcing: true, authorizeOk: true });
    const progressUpdates = [];
    let released = false;
    const tool = waitTool({ minIntervalS: 0.02, minTimeoutS: 1 });
    const res = await tool.handler(
      { label: "bg job", pid: child.pid, log_path: logFile, interval: 0.02, timeout: 10 },
      {
        toolUseId: "pid1",
        chat,
        progress: (u) => {
          progressUpdates.push(u.content[0].text);
          if (!released) {
            released = true;
            child.stdin.end();
          }
        },
      },
    );
    assert.equal(res.isError, undefined);
    assert.equal(calls.authorize, 1, "log_path read permission checked once");
    assert.ok(progressUpdates.length >= 1, "emits live progress while child is alive");
    assert.equal(res.structuredContent.status, "exited");
    assert.equal(res.structuredContent.pid, child.pid);
    assert.match(res.content[0].text, /Wait exited: bg job/);
    assert.match(res.content[0].text, /finished ok/);
  } finally {
    try {
      child?.kill();
    } catch {}
    rmSync(dir, { recursive: true, force: true });
  }
});

test("pid mode rejects unauthorized log_path before polling", async () => {
  const { chat, calls } = stubChat({ enforcing: true, authorizeOk: false, authorizeReason: "Sensitive file .env denied" });
  const tool = waitTool({ isAlive: () => true });
  const res = await tool.handler(
    { label: "secret log", pid: 999999, log_path: "/etc/shadow", interval: 2, timeout: 10 },
    { toolUseId: "pid-deny", chat },
  );
  assert.equal(res.isError, true);
  assert.match(res.content[0].text, /Sensitive file/);
  assert.equal(calls.authorize, 1);
});

test("command mode consumes predecided Antigravity PreToolUse decision without re-checking", async () => {
  const { chat, calls } = stubChat({
    enforcing: true,
    predecided: () => ({ kind: "wait-command", decision: { ok: true, outside: { note: "approved once", record: { outcome: "outside", scope: "once" } } } }),
  });
  const tool = waitTool({
    runCommand: async () => ({ exitCode: 0, output: "done", aborted: false }),
  });
  const res = await tool.handler(
    { label: "agy predecided", command: "gh pr checks 1", interval: 2, timeout: 10 },
    { toolUseId: "agy1", chat },
  );
  assert.equal(res.isError, undefined);
  assert.equal(calls.decide, 0, "predecided command is not re-checked");
  assert.equal(res.details?.cypherPermissions?.outcome, "outside");
  assert.match(res.content[0].text, /Ran outside the sandbox/);
});

test("duration mode counts down with live progress and supports abort", async () => {
  let fakeNow = 0;
  const progressUpdates = [];
  const { chat, calls } = stubChat({ enforcing: true });
  const tool = waitTool({
    minDurationS: 0.01,
    minIntervalS: 0.01,
    now: () => fakeNow,
    sleep: async (ms, signal) => {
      if (signal?.aborted) return false;
      fakeNow += ms;
      return true;
    },
  });
  const res = await tool.handler(
    { label: "cooldown", duration: 30, interval: 10 },
    { toolUseId: "dur1", chat, progress: (u) => progressUpdates.push(u.content[0].text) },
  );
  assert.equal(res.isError, undefined);
  assert.equal(calls.decide, 0);
  assert.equal(calls.authorize, 0);
  assert.equal(res.structuredContent.status, "elapsed");
  assert.equal(res.structuredContent.duration_seconds, 30);
  assert.match(res.content[0].text, /Wait completed: cooldown/);
  assert.ok(progressUpdates.includes("Waiting · cooldown · 0s / 30s"));
  assert.ok(progressUpdates.includes("Waiting · cooldown · 10s / 30s"));
  assert.ok(progressUpdates.includes("Waiting · cooldown · 20s / 30s"));

  const ac = new AbortController();
  const abortTool = waitTool({
    sleep: async (_ms, signal) =>
      new Promise((resolvePromise) => {
        signal?.addEventListener("abort", () => resolvePromise(false), { once: true });
        queueMicrotask(() => ac.abort());
      }),
  });
  const aborted = await abortTool.handler({ label: "abort delay", duration: 60 }, { toolUseId: "dur2", chat, signal: ac.signal });
  assert.equal(aborted.isError, true);
  assert.match(aborted.content[0].text, /Wait aborted: abort delay/);
});

test("pid mode with log_path and match returns early while process stays alive", async () => {
  const dir = mkdtempSync(join(tmpdir(), "cypher-wait-match-"));
  const logFile = join(dir, "dev.log");
  try {
    writeFileSync(logFile, "booting...\n");
    let ticks = 0;
    const { chat, calls } = stubChat({ cwd: dir, enforcing: true, authorizeOk: true });
    const tool = waitTool({
      minIntervalS: 0.01,
      minTimeoutS: 1,
      isAlive: () => true,
      sleep: async () => {
        ticks++;
        if (ticks === 2) writeFileSync(logFile, "booting...\nListening on http://127.0.0.1:8787\n");
        return true;
      },
    });
    const res = await tool.handler(
      { label: "wrangler dev", pid: 4242, log_path: logFile, match: "Listening on http://127\\.0\\.0\\.1:8787", interval: 0.01, timeout: 10 },
      { toolUseId: "pid-match-1", chat },
    );
    assert.equal(res.isError, undefined);
    assert.equal(calls.authorize, 1);
    assert.equal(res.structuredContent.status, "matched");
    assert.equal(res.structuredContent.pid_alive, true);
    assert.equal(res.structuredContent.checks, 3);
    assert.match(res.content[0].text, /Wait matched: wrangler dev/);
    assert.match(res.content[0].text, /Process: still running/);
    assert.match(res.content[0].text, /Listening on http:\/\/127\.0\.0\.1:8787/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
