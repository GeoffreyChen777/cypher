/**
 * Per-session bash process-group ownership for the shared multiplexed Pi worker.
 *
 * Replaces Pi's process-wide `trackedDetachedChildPids` (`pi/dist/utils/shell.js`) when
 * multiple Pi sessions share one Node worker: every `bash` command runs in its own detached
 * process group (`pgid = child.pid`) tracked strictly on its session's `SessionProcessGroups`.
 *
 * - A running call's group is killed on abort or timeout (`aborted` / `timeout:<s>`, Pi's
 *   `BashOperations` contract).
 * - Background jobs left running after the command's shell exits (`cmd &`) keep the group alive,
 *   toggle `onBackgroundActivity(true)` so Layer 1's reaper exempts this session while jobs run,
 *   and are polled every `pollMs` (default 2000ms, unref'd) until they finish on their own.
 * - Closing the session calls `reapAll()`, SIGKILLing ONLY this session's groups without ever
 *   touching sibling sessions' processes.
 */
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";

export type ReapedGroup = { pgid: number; toolUseId: string; signal: string };

export interface BashOperations {
  exec(
    command: string,
    cwd: string,
    options: { onData: (data: Buffer) => void; signal?: AbortSignal; timeout?: number; env?: NodeJS.ProcessEnv },
  ): Promise<{ exitCode: number | null }>;
}

const SIGNALS: Record<string, number> = { SIGHUP: 1, SIGINT: 2, SIGQUIT: 3, SIGKILL: 9, SIGTERM: 15 };

function killGroup(pgid: number, signal: NodeJS.Signals | 0): boolean {
  try {
    process.kill(-pgid, signal as never);
    return true;
  } catch {
    return false;
  }
}

export interface SessionProcessGroupsOptions {
  /** Called whenever detached background job presence transitions (false <-> true). */
  onBackgroundActivity?: (active: boolean) => void;
  /** Optional observer for reaped groups (tests/diagnostics). */
  onReaped?: (groups: ReapedGroup[]) => void;
  /** Background liveness poll cadence in ms (default 2000ms). */
  pollMs?: number;
}

export class SessionProcessGroups {
  private readonly live = new Map<number, { toolUseId: string; running: boolean }>();
  private watch: ReturnType<typeof setInterval> | undefined;
  private readonly onBackgroundActivity: ((active: boolean) => void) | undefined;
  private readonly onReaped: ((groups: ReapedGroup[]) => void) | undefined;
  private readonly pollMs: number;
  private bgActive = false;

  constructor(options: SessionProcessGroupsOptions = {}) {
    this.onBackgroundActivity = options.onBackgroundActivity;
    this.onReaped = options.onReaped;
    this.pollMs = options.pollMs ?? 2000;
  }

  /** All tracked process groups (running calls + detached background jobs). */
  groups(): number[] {
    return [...this.live.keys()];
  }

  /** Groups whose tool call has returned while members are still alive. */
  background(): number[] {
    return [...this.live].filter(([, group]) => !group.running).map(([pgid]) => pgid);
  }

  /** Whether any detached background process group is currently alive. */
  hasBackgroundActivity(): boolean {
    return this.background().length > 0;
  }

  /** Kill every tracked group for this session (both running and detached background jobs). */
  reapAll(): ReapedGroup[] {
    return this.reap(() => true);
  }

  /** Kill only groups of currently running bash calls (interrupt); background jobs survive until close. */
  reapRunning(): ReapedGroup[] {
    return this.reap((group) => group.running);
  }

  private syncBackground(): void {
    const next = this.background().length > 0;
    if (!next && this.watch) {
      clearInterval(this.watch);
      this.watch = undefined;
    }
    if (next === this.bgActive) return;
    this.bgActive = next;
    this.onBackgroundActivity?.(next);
  }

  private reap(which: (group: { running: boolean }) => boolean): ReapedGroup[] {
    const reaped: ReapedGroup[] = [];
    for (const [pgid, group] of [...this.live]) {
      if (!which(group)) continue;
      if (killGroup(pgid, "SIGKILL")) reaped.push({ pgid, toolUseId: group.toolUseId, signal: "SIGKILL" });
      if (!group.running) this.ended(pgid);
    }
    if (reaped.length) this.onReaped?.(reaped);
    this.syncBackground();
    return reaped;
  }

  private ended(pgid: number): void {
    if (!this.live.delete(pgid)) return;
    this.syncBackground();
  }

  private watchBackground(): void {
    this.syncBackground();
    if (this.watch || !this.background().length) return;
    this.watch = setInterval(() => {
      for (const pgid of this.background()) {
        if (!killGroup(pgid, 0)) this.ended(pgid);
      }
    }, this.pollMs);
    this.watch.unref?.();
  }

  /** Pi's `BashOperations` backend for one `bash` tool call in this session. */
  operations(toolUseId: string, shell: string): BashOperations {
    return {
      exec: (command, cwd, { onData, signal, timeout, env }) =>
        new Promise((resolve, reject) => {
          if (signal?.aborted) return reject(new Error("aborted"));
          if (!existsSync(cwd)) {
            return reject(new Error(`Working directory does not exist: ${cwd}\n\nCannot execute bash commands.`));
          }
          const child = spawn(shell, ["-c", command], {
            cwd,
            env: env ?? process.env,
            detached: true,
            stdio: ["ignore", "pipe", "pipe"],
          });
          const pgid = child.pid;
          if (!pgid) {
            child.once("error", (error) => reject(error));
            return;
          }
          this.live.set(pgid, { toolUseId, running: true });
          child.stdout?.on("data", onData);
          child.stderr?.on("data", onData);
          let timedOut = false;
          let aborted = false;
          const timer =
            typeof timeout === "number" && timeout > 0
              ? setTimeout(() => {
                  timedOut = true;
                  killGroup(pgid, "SIGKILL");
                }, timeout * 1000)
              : undefined;
          const onAbort = () => {
            aborted = true;
            if (killGroup(pgid, "SIGKILL")) this.onReaped?.([{ pgid, toolUseId, signal: "SIGKILL" }]);
          };
          signal?.addEventListener("abort", onAbort, { once: true });
          let settled = false;
          const finish = (code: number | null, signalName: NodeJS.Signals | null, error?: Error) => {
            if (settled) return;
            settled = true;
            if (timer) clearTimeout(timer);
            signal?.removeEventListener("abort", onAbort);
            child.stdout?.removeListener("data", onData);
            child.stderr?.removeListener("data", onData);
            child.stdout?.resume();
            child.stderr?.resume();
            const group = this.live.get(pgid);
            if (group) group.running = false;
            if (error || aborted || timedOut || !killGroup(pgid, 0)) this.ended(pgid);
            else this.watchBackground();
            if (error) return reject(error);
            if (aborted) return reject(new Error("aborted"));
            if (timedOut) return reject(new Error(`timeout:${timeout}`));
            resolve({ exitCode: code ?? (signalName ? 128 + (SIGNALS[signalName] ?? 0) : 1) });
          };
          child.once("error", (error) => finish(null, null, error));
          // Not `close`: a detached background process holding inherited pipes must not block tool return.
          child.once("exit", (code, signalName) => {
            let pending = 2;
            const done = () => {
              if (--pending === 0) finish(code, signalName);
            };
            const drain = (stream: NodeJS.ReadableStream | null) => {
              let once = false;
              let drainTimer: ReturnType<typeof setTimeout> | undefined;
              const ended = () => {
                if (once) return;
                once = true;
                if (drainTimer) clearTimeout(drainTimer);
                done();
              };
              if (!stream || (stream as { readableEnded?: boolean }).readableEnded) return ended();
              drainTimer = setTimeout(ended, 100);
              drainTimer.unref?.();
              stream.once("end", ended);
            };
            drain(child.stdout);
            drain(child.stderr);
          });
        }),
    };
  }
}
