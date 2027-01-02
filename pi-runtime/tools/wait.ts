/**
 * Unified synchronous `wait` tool for Pi, Claude, and Antigravity: polls a shell command condition
 * or waits for a background process (`pid`) to exit in a single tool call with live single-line
 * progress updates (`tool_execution_update` / `toolProgress`), zero-degradation permission
 * enforcement, and immediate `AbortSignal` cancellation.
 *
 * Pure JSON Schema (no npm dependencies) so it works across all three runtimes and direct unit tests.
 */
import { spawn } from "node:child_process";
import * as nodeFs from "node:fs/promises";
import { resolve } from "node:path";

import { checkedReadFile, PermissionDenied } from "../policy/core.ts";
import type { Approved, PermissionRecord, Permissions } from "../policy/core.ts";
import { decideCommand } from "../policy/decide.ts";
import type { CommandDecision, Predecided } from "../policy/decide.ts";
import type { RequestHost } from "../policy/host.ts";
import { DENIAL_TEXT, parseDenials, scrubEnv, wrapCommand, writePolicyFile } from "../policy/sandbox.ts";
import { overlaySessionBashEnv } from "../session-context.ts";
import type { CypherTool, ToolResult } from "./tool.ts";

export const WAIT_DEFAULT_INTERVAL_S = 10;
export const WAIT_MIN_INTERVAL_S = 2;
export const WAIT_MAX_INTERVAL_S = 120;
export const WAIT_DEFAULT_TIMEOUT_S = 600;
export const WAIT_MIN_TIMEOUT_S = 5;
export const WAIT_MAX_TIMEOUT_S = 1800;

export const WAIT_UNTIL_MODES = ["exit_zero", "exit_nonzero", "output_match", "output_not_match"] as const;
export type WaitUntilMode = (typeof WAIT_UNTIL_MODES)[number];

const MAX_CAPTURED_BYTES = 256 * 1024;
const MAX_OUTPUT_LINES = 200;
const MAX_OUTPUT_BYTES = 16 * 1024;
const MAX_PROGRESS_LINE_CHARS = 240;

/** The subset of CheckedChat that `wait` needs. */
export interface WaitChat {
  cwd: string;
  permissions(): Permissions;
  request(signal: AbortSignal | undefined, toolUseId: string): RequestHost;
  branch(): readonly unknown[];
  shell(): { shellPath?: string; commandPrefix?: string; shell: string };
  predecided?(toolUseId: string): Predecided | undefined;
}

export interface WaitParams {
  label: string;
  command?: string;
  until?: WaitUntilMode;
  match?: string;
  pid?: number;
  log_path?: string;
  interval?: number;
  timeout?: number;
  escalate?: { label?: string; reason?: string; patterns?: string[][] };
}

export interface WaitToolOptions {
  /** Override minimum/maximum bounds in tests so unit tests complete in milliseconds. */
  minIntervalS?: number;
  minTimeoutS?: number;
  /** Override process-alive probe in tests. */
  isAlive?: (pid: number) => boolean;
  /** Override single command execution in tests. */
  runCommand?: (spec: {
    shell: string;
    command: string;
    cwd: string;
    env: NodeJS.ProcessEnv;
    signal?: AbortSignal;
  }) => Promise<ShellCheckResult>;
  /** Override sleep in tests. */
  sleep?: (ms: number, signal?: AbortSignal) => Promise<boolean>;
  /** Override wall clock in tests. */
  now?: () => number;
}

export interface ShellCheckResult {
  exitCode: number | null;
  output: string;
  aborted: boolean;
}

export const WAIT_PARAMETERS = {
  type: "object",
  additionalProperties: false,
  required: ["label"],
  properties: {
    label: {
      type: "string",
      minLength: 1,
      maxLength: 120,
      description: 'Short semantic label shown in the single-line transcript chip (e.g. "PR #186 CI", "cargo test", "dev server :8080")',
    },
    command: {
      type: "string",
      description: "Shell command to run periodically until the condition is met (mutually exclusive with pid)",
    },
    until: {
      type: "string",
      enum: [...WAIT_UNTIL_MODES],
      description: 'Condition for command mode: "exit_zero" (default), "exit_nonzero", "output_match", or "output_not_match"',
    },
    match: {
      type: "string",
      description: 'Regular expression required when until is "output_match" or "output_not_match"',
    },
    pid: {
      type: "integer",
      minimum: 1,
      description: "Process ID of a background job to wait for until it exits (mutually exclusive with command)",
    },
    log_path: {
      type: "string",
      description: "Optional path to a log file to read trailing lines from in pid mode (checked against read file permissions)",
    },
    interval: {
      type: "number",
      minimum: WAIT_MIN_INTERVAL_S,
      maximum: WAIT_MAX_INTERVAL_S,
      description: "Seconds between checks (default: 10, range: 2..=120)",
    },
    timeout: {
      type: "number",
      minimum: WAIT_MIN_TIMEOUT_S,
      maximum: WAIT_MAX_TIMEOUT_S,
      description: "Maximum total seconds to wait before timing out (default: 600, range: 5..=1800)",
    },
    escalate: {
      type: "object",
      description:
        "Ask to run the check command outside the sandbox, as the user (command mode only; approved once before polling starts). Use only when the command needs something the sandbox withholds.",
      required: ["label", "reason"],
      properties: {
        label: {
          type: "string",
          description: 'What the command is for, in plain words the user understands, e.g. "Check PR #186 CI status"',
        },
        reason: {
          type: "string",
          description: "Why it needs what the sandbox withholds",
        },
        patterns: {
          type: "array",
          items: { type: "array", items: { type: "string" } },
          description: "Optional patterns for later commands like this one, matching bash's escalate.patterns.",
        },
      },
    },
  },
} as const;

export function formatElapsed(ms: number): string {
  const totalSec = Math.max(0, Math.floor(ms / 1000));
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  return mins > 0 ? `${mins}m ${secs}s` : `${secs}s`;
}

export function truncateOutput(raw: string, maxLines = MAX_OUTPUT_LINES, maxBytes = MAX_OUTPUT_BYTES): { text: string; truncated: boolean } {
  const normalized = raw.replace(/\r\n/g, "\n");
  if (!normalized) return { text: "", truncated: false };
  const lines = normalized.split("\n");
  let truncated = false;
  let kept = lines;
  if (lines.length > maxLines) {
    kept = lines.slice(-maxLines);
    truncated = true;
  }
  let text = kept.join("\n");
  const buf = Buffer.from(text, "utf8");
  if (buf.byteLength > maxBytes) {
    text = buf.subarray(-maxBytes).toString("utf8");
    const firstNewline = text.indexOf("\n");
    if (firstNewline >= 0 && firstNewline < text.length - 1) text = text.slice(firstNewline + 1);
    truncated = true;
  }
  return { text, truncated };
}

export function lastNonEmptyLine(raw: string, maxChars = MAX_PROGRESS_LINE_CHARS): string {
  const lines = raw.replace(/\r\n/g, "\n").split("\n");
  for (let i = lines.length - 1; i >= 0; i--) {
    const trimmed = lines[i]!.trim();
    if (!trimmed) continue;
    return trimmed.length > maxChars ? `${trimmed.slice(0, maxChars - 1)}…` : trimmed;
  }
  return "";
}

/** Check whether a process exists without sending a terminating signal. */
export function isProcessAlive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error: any) {
    if (error?.code === "EPERM") return true;
    return false;
  }
}

export function sleepAbortable(ms: number, signal?: AbortSignal): Promise<boolean> {
  if (ms <= 0) return Promise.resolve(!signal?.aborted);
  if (signal?.aborted) return Promise.resolve(false);
  return new Promise((resolvePromise) => {
    const onAbort = () => {
      clearTimeout(timer);
      resolvePromise(false);
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolvePromise(true);
    }, ms);
    timer.unref?.();
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}

function killGroup(child: ReturnType<typeof spawn>, sig: NodeJS.Signals): void {
  if (child.pid) {
    try {
      process.kill(-child.pid, sig);
      return;
    } catch {
      // Process group already gone or not detached; fall back to direct child kill.
    }
  }
  try {
    child.kill(sig);
  } catch {
    // Already exited.
  }
}

export function runSingleShellCheck(spec: {
  shell: string;
  command: string;
  cwd: string;
  env: NodeJS.ProcessEnv;
  signal?: AbortSignal;
}): Promise<ShellCheckResult> {
  if (spec.signal?.aborted) {
    return Promise.resolve({ exitCode: null, output: "", aborted: true });
  }
  return new Promise((resolvePromise) => {
    let settled = false;
    let aborted = false;
    let hardKill: ReturnType<typeof setTimeout> | undefined;
    const chunks: Buffer[] = [];
    let totalBytes = 0;

    const append = (chunk: Buffer) => {
      chunks.push(chunk);
      totalBytes += chunk.byteLength;
      while (totalBytes > MAX_CAPTURED_BYTES && chunks.length > 1) {
        totalBytes -= chunks.shift()!.byteLength;
      }
    };

    const child = spawn(spec.shell, ["-c", spec.command], {
      cwd: spec.cwd,
      env: spec.env,
      stdio: ["ignore", "pipe", "pipe"],
      detached: true,
    });

    const finish = (exitCode: number | null) => {
      if (settled) return;
      settled = true;
      spec.signal?.removeEventListener("abort", onAbort);
      if (hardKill) clearTimeout(hardKill);
      const output = Buffer.concat(chunks).toString("utf8");
      resolvePromise({ exitCode, output, aborted });
    };

    const onAbort = () => {
      aborted = true;
      killGroup(child, "SIGTERM");
      hardKill = setTimeout(() => killGroup(child, "SIGKILL"), 500);
      hardKill.unref?.();
    };

    spec.signal?.addEventListener("abort", onAbort, { once: true });
    child.stdout?.on("data", append);
    child.stderr?.on("data", append);
    child.on("error", (err) => {
      append(Buffer.from(err.message, "utf8"));
      finish(127);
    });
    child.on("close", (code, sig) => {
      finish(code ?? (sig ? 128 : 0));
    });
  });
}

type ValidatedWait =
  | {
      ok: true;
      mode: "command";
      label: string;
      command: string;
      until: WaitUntilMode;
      regex?: RegExp;
      intervalMs: number;
      timeoutMs: number;
      escalate?: { label?: string; reason?: string; patterns?: string[][] };
    }
  | {
      ok: true;
      mode: "pid";
      label: string;
      pid: number;
      logPath?: string;
      intervalMs: number;
      timeoutMs: number;
    }
  | { ok: false; error: string };

export function validateWaitParams(
  raw: Partial<WaitParams> | undefined,
  limits: { minIntervalS?: number; minTimeoutS?: number } = {},
): ValidatedWait {
  const minIntervalS = limits.minIntervalS ?? WAIT_MIN_INTERVAL_S;
  const minTimeoutS = limits.minTimeoutS ?? WAIT_MIN_TIMEOUT_S;
  const params = raw && typeof raw === "object" ? raw : {};

  const label = typeof params.label === "string" ? params.label.trim() : "";
  if (!label) return { ok: false, error: "'label' is required and must be a non-empty string." };

  const hasCommand = typeof params.command === "string" && params.command.trim().length > 0;
  const hasPid = params.pid !== undefined;
  if (hasCommand && hasPid) return { ok: false, error: "Provide either 'command' or 'pid', not both." };
  if (!hasCommand && !hasPid) return { ok: false, error: "Provide either 'command' or 'pid'." };

  const intervalS = params.interval === undefined ? WAIT_DEFAULT_INTERVAL_S : Number(params.interval);
  if (!Number.isFinite(intervalS) || intervalS < minIntervalS || intervalS > WAIT_MAX_INTERVAL_S) {
    return { ok: false, error: `'interval' must be between ${minIntervalS} and ${WAIT_MAX_INTERVAL_S} seconds.` };
  }
  const timeoutS = params.timeout === undefined ? WAIT_DEFAULT_TIMEOUT_S : Number(params.timeout);
  if (!Number.isFinite(timeoutS) || timeoutS < minTimeoutS || timeoutS > WAIT_MAX_TIMEOUT_S) {
    return { ok: false, error: `'timeout' must be between ${minTimeoutS} and ${WAIT_MAX_TIMEOUT_S} seconds.` };
  }

  if (hasCommand) {
    if (params.log_path !== undefined) return { ok: false, error: "'log_path' is only supported in 'pid' mode." };
    const until = (params.until ?? "exit_zero") as WaitUntilMode;
    if (!WAIT_UNTIL_MODES.includes(until)) {
      return { ok: false, error: `'until' must be one of: ${WAIT_UNTIL_MODES.join(", ")}.` };
    }
    const needsMatch = until === "output_match" || until === "output_not_match";
    let regex: RegExp | undefined;
    if (needsMatch) {
      if (typeof params.match !== "string" || params.match.length === 0) {
        return { ok: false, error: `'match' is required when until="${until}".` };
      }
      try {
        regex = new RegExp(params.match);
      } catch (err) {
        return { ok: false, error: `Invalid 'match' regular expression: ${err instanceof Error ? err.message : String(err)}` };
      }
    } else if (params.match !== undefined && params.match !== "") {
      return { ok: false, error: `'match' is only used with until="output_match" or "output_not_match".` };
    }
    return {
      ok: true,
      mode: "command",
      label,
      command: params.command!,
      until,
      regex,
      intervalMs: Math.round(intervalS * 1000),
      timeoutMs: Math.round(timeoutS * 1000),
      escalate: params.escalate && typeof params.escalate === "object" ? params.escalate : undefined,
    };
  }

  const pid = params.pid;
  if (typeof pid !== "number" || !Number.isInteger(pid) || pid < 1) {
    return { ok: false, error: "'pid' must be a positive integer." };
  }
  if (params.until !== undefined || params.match !== undefined || params.escalate !== undefined) {
    return { ok: false, error: "'until', 'match', and 'escalate' are only supported in 'command' mode." };
  }
  const logPath = typeof params.log_path === "string" && params.log_path.trim().length > 0 ? params.log_path.trim() : undefined;
  return {
    ok: true,
    mode: "pid",
    label,
    pid,
    logPath,
    intervalMs: Math.round(intervalS * 1000),
    timeoutMs: Math.round(timeoutS * 1000),
  };
}

const withRecord = (result: ToolResult, record: PermissionRecord | undefined): ToolResult =>
  record ? { ...result, details: { ...(result.details as object | undefined), cypherPermissions: record } } : result;

const refused = (reason: string, record: Omit<PermissionRecord, "outcome"> = {}): ToolResult => ({
  content: [{ type: "text", text: reason }],
  details: { cypherPermissions: { outcome: "denied", ...record } },
  isError: true,
});

function formatProgress(label: string, elapsedMs: number, checks: number, snippet: string): string {
  const head = `Waiting · ${label} · ${formatElapsed(elapsedMs)} (check #${checks})`;
  return snippet ? `${head}\n${snippet}` : head;
}

function conditionMet(until: WaitUntilMode, exitCode: number | null, output: string, regex?: RegExp): boolean {
  switch (until) {
    case "exit_zero":
      return exitCode === 0;
    case "exit_nonzero":
      return exitCode !== null && exitCode !== 0;
    case "output_match":
      return Boolean(regex && regex.test(output));
    case "output_not_match":
      return Boolean(regex && !regex.test(output));
  }
}

function buildFinalText(info: {
  status: "satisfied" | "exited" | "timed_out";
  label: string;
  elapsedMs: number;
  checks: number;
  exitCode?: number | null;
  pid?: number;
  logPath?: string;
  output: string;
  truncated: boolean;
  outsideNote?: string;
}): string {
  const title =
    info.status === "satisfied"
      ? `Wait satisfied: ${info.label}`
      : info.status === "exited"
        ? `Wait exited: ${info.label}`
        : `Wait timed out: ${info.label}`;
  const meta = [`Status: ${info.status}`, `Elapsed: ${formatElapsed(info.elapsedMs)}`, `Checks: ${info.checks}`];
  if (info.exitCode !== undefined && info.exitCode !== null) meta.push(`Exit code: ${info.exitCode}`);
  if (info.pid !== undefined) meta.push(`PID: ${info.pid}`);
  const lines = [title, meta.join(" | ")];
  if (info.output.trim().length > 0) {
    const header = info.logPath ? `Log tail (${info.logPath}):` : "Last output:";
    const prefix = info.truncated ? "[output truncated to tail]\n" : "";
    lines.push("", header, `${prefix}${info.output}`);
  }
  if (info.outsideNote) lines.push("", info.outsideNote);
  return lines.join("\n");
}

export function waitTool(options: WaitToolOptions = {}): CypherTool<WaitParams, WaitChat> {
  const now = options.now ?? (() => Date.now());
  const isAlive = options.isAlive ?? isProcessAlive;
  const runCommand = options.runCommand ?? runSingleShellCheck;
  const sleep = options.sleep ?? sleepAbortable;

  return {
    name: "wait",
    label: "Wait",
    description:
      "Wait synchronously in a single tool call until a shell command satisfies a condition (`exit_zero`, `exit_nonzero`, `output_match`, or `output_not_match`) or a background process (`pid`) exits, streaming live progress on one line.",
    promptSnippet: "Wait synchronously for a command condition or background process (pid) to finish",
    promptGuidelines: [
      "Prefer `wait` over writing `for`/`while` + `sleep` loops in `bash` or issuing repeated polling `bash` calls whenever waiting for CI runs, builds, tests, deployments, background jobs, or external readiness conditions.",
      "Always give `wait` a concise semantic `label` (e.g. \"PR #186 CI\", \"cargo test\", \"dev server :8080\"); it is shown directly in the single-line transcript chip.",
      "In `command` mode, permissions and sandboxing match `bash` and are approved once before polling begins (pass `escalate` only when the check command needs access outside the sandbox). In `pid` mode, `log_path` is optional and follows read file permissions.",
    ],
    parameters: WAIT_PARAMETERS,
    async handler(rawParams, { signal, progress, toolUseId: id, chat }) {
      const validated = validateWaitParams(rawParams, {
        minIntervalS: options.minIntervalS,
        minTimeoutS: options.minTimeoutS,
      });
      if (!validated.ok) {
        return { content: [{ type: "text", text: validated.error }], isError: true };
      }

      const emitProgress = (elapsedMs: number, checks: number, rawOutput: string) => {
        if (!progress) return;
        const snippet = lastNonEmptyLine(rawOutput);
        progress({ content: [{ type: "text", text: formatProgress(validated.label, elapsedMs, checks, snippet) }] });
      };

      if (validated.mode === "pid") {
        return runPidWait(validated, { id, signal, chat, emitProgress, isAlive, sleep, now });
      }
      return runCommandWait(validated, { id, signal, chat, emitProgress, runCommand, sleep, now });
    },
  };
}

async function runPidWait(
  spec: Extract<ValidatedWait, { ok: true; mode: "pid" }>,
  ctx: {
    id: string;
    signal?: AbortSignal;
    chat: WaitChat;
    emitProgress: (elapsedMs: number, checks: number, rawOutput: string) => void;
    isAlive: (pid: number) => boolean;
    sleep: (ms: number, signal?: AbortSignal) => Promise<boolean>;
    now: () => number;
  },
): Promise<ToolResult> {
  const { id, signal, chat, emitProgress, isAlive, sleep, now } = ctx;
  const st = chat.permissions();
  let approved: Approved | undefined;
  let authRecord: PermissionRecord | undefined;

  if (spec.logPath) {
    const pre = chat.predecided?.(id);
    if (pre?.kind === "wait-pid") {
      approved = pre.approved;
      authRecord = pre.record;
    } else {
      await st.syncLevel();
      const requests = [{ capability: "read" as const, path: spec.logPath }];
      if (!st.enforcing) {
        if (st.floorOnly) {
          const held = await st.fullAccessFiles(requests, { tool: "wait", toolCallId: id }, chat.request(signal, id));
          if (!held.ok) return refused(held.reason);
        }
      } else {
        const auth = await st.authorize(requests, { tool: "wait", toolCallId: id }, chat.request(signal, id));
        if (!auth.ok) return refused(auth.reason);
        approved = auth.approved;
        authRecord = auth.record;
      }
    }
  }

  const readLogTail = async (): Promise<string> => {
    if (!spec.logPath) return "";
    try {
      const buf = approved
        ? await checkedReadFile(st, spec.logPath, approved)
        : await nodeFs.readFile(resolve(chat.cwd, spec.logPath));
      return buf.toString("utf8");
    } catch (error: any) {
      if (error instanceof PermissionDenied) throw error;
      if (error?.code === "ENOENT") return "";
      return "";
    }
  };

  const startedAt = now();
  const deadline = startedAt + spec.timeoutMs;
  let checks = 0;
  let lastLog = "";

  while (true) {
    if (signal?.aborted) {
      const elapsedMs = now() - startedAt;
      return {
        content: [{ type: "text", text: `Wait aborted: ${spec.label} (after ${formatElapsed(elapsedMs)}, ${checks} check(s))` }],
        isError: true,
      };
    }

    checks++;
    const alive = isAlive(spec.pid);
    try {
      lastLog = await readLogTail();
    } catch (error) {
      if (error instanceof PermissionDenied) return refused(error.message);
      throw error;
    }
    const elapsedMs = now() - startedAt;

    if (!alive) {
      const { text: tail, truncated } = truncateOutput(lastLog);
      return withRecord(
        {
          content: [
            {
              type: "text",
              text: buildFinalText({
                status: "exited",
                label: spec.label,
                elapsedMs,
                checks,
                pid: spec.pid,
                logPath: spec.logPath,
                output: tail,
                truncated,
              }),
            },
          ],
          structuredContent: {
            status: "exited",
            label: spec.label,
            elapsed_seconds: Math.round(elapsedMs / 1000),
            checks,
            pid: spec.pid,
            ...(spec.logPath ? { log_path: spec.logPath } : {}),
            ...(tail ? { output: tail, truncated } : {}),
          },
        },
        authRecord,
      );
    }

    emitProgress(elapsedMs, checks, lastLog);
    const remainingMs = deadline - now();
    if (remainingMs <= 0) {
      const { text: tail, truncated } = truncateOutput(lastLog);
      return withRecord(
        {
          content: [
            {
              type: "text",
              text: buildFinalText({
                status: "timed_out",
                label: spec.label,
                elapsedMs: now() - startedAt,
                checks,
                pid: spec.pid,
                logPath: spec.logPath,
                output: tail,
                truncated,
              }),
            },
          ],
          structuredContent: {
            status: "timed_out",
            label: spec.label,
            elapsed_seconds: Math.round((now() - startedAt) / 1000),
            checks,
            pid: spec.pid,
            ...(spec.logPath ? { log_path: spec.logPath } : {}),
            ...(tail ? { output: tail, truncated } : {}),
          },
        },
        authRecord,
      );
    }

    const slept = await sleep(Math.min(spec.intervalMs, remainingMs), signal);
    if (!slept) {
      const elapsed = now() - startedAt;
      return {
        content: [{ type: "text", text: `Wait aborted: ${spec.label} (after ${formatElapsed(elapsed)}, ${checks} check(s))` }],
        isError: true,
      };
    }
  }
}

async function runCommandWait(
  spec: Extract<ValidatedWait, { ok: true; mode: "command" }>,
  ctx: {
    id: string;
    signal?: AbortSignal;
    chat: WaitChat;
    emitProgress: (elapsedMs: number, checks: number, rawOutput: string) => void;
    runCommand: (spec: {
      shell: string;
      command: string;
      cwd: string;
      env: NodeJS.ProcessEnv;
      signal?: AbortSignal;
    }) => Promise<ShellCheckResult>;
    sleep: (ms: number, signal?: AbortSignal) => Promise<boolean>;
    now: () => number;
  },
): Promise<ToolResult> {
  const { id, signal, chat, emitProgress, runCommand, sleep, now } = ctx;
  const st = chat.permissions();
  const { shellPath, commandPrefix, shell } = chat.shell();
  const execShell = shellPath || shell || "/bin/bash";
  const fullCommand = commandPrefix ? `${commandPrefix}\n${spec.command}` : spec.command;
  const marker = st.processMarker;
  const marked = (env: NodeJS.ProcessEnv) => (marker ? { ...env, [marker.name]: marker.value } : env);

  const pre = chat.predecided?.(id);
  let decided: CommandDecision | undefined;
  let fullAccess = false;
  if (pre?.kind === "wait-command-full-access") {
    fullAccess = true;
  } else if (pre?.kind === "wait-command") {
    decided = pre.decision;
  } else {
    await st.syncLevel();
    if (!st.enforcing) {
      if (st.floorOnly) {
        const held = await st.fullAccessCommand(spec.command, chat.cwd, chat.request(signal, id));
        if (!held.ok) return refused(held.reason);
      }
      fullAccess = true;
    } else {
      st.shellPrefix = Boolean(commandPrefix);
      decided = await decideCommand(st, spec.command, chat.cwd, spec.escalate, chat.branch(), () => chat.request(signal, id));
    }
  }

  if (decided && !decided.ok) {
    return refused(decided.reason, { purpose: decided.purpose });
  }

  const ranOutside = decided?.outside;
  const sandboxed = !fullAccess && !ranOutside;
  const outsideNote = ranOutside ? `[permissions] Ran outside the sandbox (${ranOutside.note}).` : undefined;

  let policyFile: { path: string; dispose(): void } | undefined;
  let compiled: Awaited<ReturnType<Permissions["compile"]>> | undefined;
  let checkCommand = fullCommand;
  let checkEnv: NodeJS.ProcessEnv = marked(overlaySessionBashEnv(process.env));

  if (sandboxed) {
    const proxyPort = await st.proxyPort();
    compiled = await st.compile({ signal, proxyPort });
    const viaProxy = compiled.policy.network.httpProxyPort;
    policyFile = writePolicyFile(compiled.policy);
    const binary = st.status.binary!;
    checkCommand = wrapCommand(binary, policyFile.path, shell, fullCommand);
    checkEnv = marked({
      ...scrubEnv(overlaySessionBashEnv(process.env), st.config.envScrub),
      ...(viaProxy !== undefined ? st.proxyEnv(viaProxy) : {}),
    });
    st.beginCommand(id, spec.command, chat.request(signal, id));
  }

  const startedAt = now();
  const deadline = startedAt + spec.timeoutMs;
  let checks = 0;
  let lastOutput = "";
  let lastExitCode: number | null = null;

  try {
    while (true) {
      if (signal?.aborted) {
        const elapsedMs = now() - startedAt;
        return {
          content: [{ type: "text", text: `Wait aborted: ${spec.label} (after ${formatElapsed(elapsedMs)}, ${checks} check(s))` }],
          isError: true,
        };
      }

      const remainingBefore = deadline - now();
      if (checks > 0 && remainingBefore <= 0) break;

      checks++;
      emitProgress(now() - startedAt, checks, lastOutput);

      const checkTimeoutMs = Math.max(100, deadline - now());
      const timeoutSignal = AbortSignal.timeout(checkTimeoutMs);
      const checkSignal = signal ? AbortSignal.any([signal, timeoutSignal]) : timeoutSignal;

      const res = await runCommand({
        shell: execShell,
        command: checkCommand,
        cwd: chat.cwd,
        env: checkEnv,
        signal: checkSignal,
      });

      if (signal?.aborted) {
        const elapsedMs = now() - startedAt;
        return {
          content: [{ type: "text", text: `Wait aborted: ${spec.label} (after ${formatElapsed(elapsedMs)}, ${checks} check(s))` }],
          isError: true,
        };
      }

      let cleanOutput = res.output;
      if (sandboxed && compiled) {
        const { denials, rest } = parseDenials(res.output);
        cleanOutput = rest;
        const blocked = denials.length > 0 || (res.exitCode !== 0 && DENIAL_TEXT.test(rest));
        if (blocked) {
          for (const denial of denials) {
            st.audit.write({
              tool: "wait",
              capability: denial.kind === "network" ? "network" : denial.operation,
              paths: [denial.target],
              decision: "deny",
              decidedBy: "sandbox",
            });
          }
          const { text: tail } = truncateOutput(rest);
          return withRecord(
            {
              content: [{ type: "text", text: `${tail}\n\n${st.denialHint(compiled, denials)}`.trim() }],
              isError: true,
            },
            { outcome: "blocked" },
          );
        }
      }

      lastOutput = cleanOutput;
      lastExitCode = res.exitCode;
      const elapsedMs = now() - startedAt;

      if (!res.aborted && conditionMet(spec.until, res.exitCode, cleanOutput, spec.regex)) {
        const { text: tail, truncated } = truncateOutput(cleanOutput);
        return withRecord(
          {
            content: [
              {
                type: "text",
                text: buildFinalText({
                  status: "satisfied",
                  label: spec.label,
                  elapsedMs,
                  checks,
                  exitCode: res.exitCode,
                  output: tail,
                  truncated,
                  outsideNote,
                }),
              },
            ],
            structuredContent: {
              status: "satisfied",
              label: spec.label,
              elapsed_seconds: Math.round(elapsedMs / 1000),
              checks,
              exit_code: res.exitCode,
              output: tail,
              truncated,
            },
          },
          ranOutside?.record,
        );
      }

      emitProgress(elapsedMs, checks, cleanOutput);

      const remainingMs = deadline - now();
      if (remainingMs <= 0) break;

      const slept = await sleep(Math.min(spec.intervalMs, remainingMs), signal);
      if (!slept) {
        const elapsed = now() - startedAt;
        return {
          content: [{ type: "text", text: `Wait aborted: ${spec.label} (after ${formatElapsed(elapsed)}, ${checks} check(s))` }],
          isError: true,
        };
      }
    }

    const elapsedMs = now() - startedAt;
    const { text: tail, truncated } = truncateOutput(lastOutput);
    return withRecord(
      {
        content: [
          {
            type: "text",
            text: buildFinalText({
              status: "timed_out",
              label: spec.label,
              elapsedMs,
              checks,
              exitCode: lastExitCode,
              output: tail,
              truncated,
              outsideNote,
            }),
          },
        ],
        structuredContent: {
          status: "timed_out",
          label: spec.label,
          elapsed_seconds: Math.round(elapsedMs / 1000),
          checks,
          exit_code: lastExitCode,
          output: tail,
          truncated,
        },
      },
      ranOutside?.record,
    );
  } finally {
    if (sandboxed) st.endCommand(id);
    policyFile?.dispose();
  }
}
