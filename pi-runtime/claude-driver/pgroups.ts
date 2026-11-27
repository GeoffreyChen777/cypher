/**
 * Process ownership for the Claude runtime's `bash` (docs/design/runtimes.md §6.3): every
 * command runs in a new process group (a detached spawn: pgid = the shell's pid), and the
 * group is recorded in the chat's pid file so the engine can sweep it if the driver dies.
 *
 * Pid file (the contract with crates/harness/src/claude/): the path is `CYPHER_CLAUDE_PID_FILE`
 * (set by Rust per chat; unset, e.g. in unit tests, a file under os.tmpdir()). Append-only, one
 * `appendFileSync` per JSON line:
 *   {"op":"spawn","pgid":<int>,"pid":<int>,"startMs":<epoch ms>,"toolUseId":"toolu_…","chatId":"…"|null}
 *   {"op":"exit","pgid":<int>}   once nothing of the group runs any more (leader and background jobs).
 * Rust sweeps every spawned-but-not-exited pgid on driver exit and at engine boot (the leader's
 * start time against startMs while it runs; a group whose leader is gone but which still has
 * members is the leader's background jobs). A call returns when its leader exits: what it
 * started with `cmd &` keeps running in the group, as on Pi (owner decision 2026-11-27, §6.3),
 * and stays recorded until it ends or the driver closes. The driver kills a running call's group
 * on its abort and timeout, the running calls' groups on interrupt, every recorded group
 * (background jobs too) on close, and reports those as a `reaped` frame.
 *
 * `bashOperations` is Pi's `BashOperations.exec` contract (pi-coding-agent tools/bash.js
 * `createLocalShellOperations`): stream output to `onData`, `aborted` / `timeout:<s>` errors.
 */
import { spawn } from "node:child_process";
import { appendFileSync, mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

export type Reaped = { pgid: number; toolUseId: string; signal: string };

export interface BashOperations {
  exec(command: string, cwd: string, options: { onData: (data: Buffer) => void; signal?: AbortSignal; timeout?: number; env?: NodeJS.ProcessEnv }): Promise<{ exitCode: number | null }>;
}

const SIGNALS: Record<string, number> = { SIGHUP: 1, SIGINT: 2, SIGQUIT: 3, SIGKILL: 9, SIGTERM: 15 };

function killGroup(pgid: number, signal: NodeJS.Signals): boolean {
  try {
    process.kill(-pgid, signal);
    return true;
  } catch {
    return false;
  }
}

export class ProcessGroups {
  readonly pidFile: string;
  private readonly chatId: string | null;
  /** Recorded groups not known to be gone; `running` while the call's leader has not exited. */
  private live = new Map<number, { toolUseId: string; running: boolean }>();
  private watch: ReturnType<typeof setInterval> | undefined;
  private readonly onReaped: (groups: Reaped[]) => void;

  constructor(options: { pidFile?: string; chatId?: string | null; onReaped: (groups: Reaped[]) => void }) {
    this.pidFile = options.pidFile || process.env.CYPHER_CLAUDE_PID_FILE || join(tmpdir(), `cypher-claude-${process.pid}.pids.jsonl`);
    this.chatId = options.chatId ?? (process.env.CYPHER_CHAT_ID || null);
    this.onReaped = options.onReaped;
    mkdirSync(dirname(this.pidFile), { recursive: true });
  }

  private record(line: Record<string, unknown>): void {
    try {
      appendFileSync(this.pidFile, `${JSON.stringify(line)}\n`);
    } catch {
      // The sweep is a backstop; a command must not fail because its record could not be written.
    }
  }

  /** The groups still running. */
  groups(): number[] {
    return [...this.live.keys()];
  }

  /** The groups whose call has returned and which still run (background jobs). */
  background(): number[] {
    return [...this.live].filter(([, group]) => !group.running).map(([pgid]) => pgid);
  }

  /** Kill every recorded group, background jobs too (close): SIGKILL to the whole group, reported as `reaped`. */
  reapAll(): Reaped[] {
    return this.reap(() => true);
  }

  /** Kill the groups of calls still running (interrupt); background jobs stay until close. */
  reapRunning(): Reaped[] {
    return this.reap((group) => group.running);
  }

  private reap(which: (group: { running: boolean }) => boolean): Reaped[] {
    const reaped: Reaped[] = [];
    for (const [pgid, group] of [...this.live]) {
      if (!which(group)) continue;
      if (killGroup(pgid, "SIGKILL")) reaped.push({ pgid, toolUseId: group.toolUseId, signal: "SIGKILL" });
      if (!group.running) this.ended(pgid);
    }
    if (reaped.length) this.onReaped(reaped);
    return reaped;
  }

  /** A group nothing runs in any more: its record closes. */
  private ended(pgid: number): void {
    if (!this.live.delete(pgid)) return;
    this.record({ op: "exit", pgid });
    if (!this.background().length && this.watch) {
      clearInterval(this.watch);
      this.watch = undefined;
    }
  }

  /** Close the records of background groups that ended on their own (every 2 s while there are any). */
  private watchBackground(): void {
    if (this.watch) return;
    this.watch = setInterval(() => {
      for (const pgid of this.background()) if (!killGroup(pgid, 0 as never)) this.ended(pgid);
    }, 2000);
    this.watch.unref?.();
  }

  /** Pi's bash operations for one call: the command in its own recorded process group. */
  operations(toolUseId: string, shell: string): BashOperations {
    return {
      exec: (command, cwd, { onData, signal, timeout, env }) =>
        new Promise((resolve, reject) => {
          if (signal?.aborted) return reject(new Error("aborted"));
          const child = spawn(shell, ["-c", command], { cwd, env: env ?? process.env, detached: true, stdio: ["ignore", "pipe", "pipe"] });
          const pgid = child.pid;
          if (!pgid) {
            child.once("error", (error) => reject(error));
            return;
          }
          this.live.set(pgid, { toolUseId, running: true });
          this.record({ op: "spawn", pgid, pid: pgid, startMs: Date.now(), toolUseId, chatId: this.chatId });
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
            if (killGroup(pgid, "SIGKILL")) this.onReaped([{ pgid, toolUseId, signal: "SIGKILL" }]);
          };
          signal?.addEventListener("abort", onAbort, { once: true });
          let settled = false;
          const finish = (code: number | null, signalName: NodeJS.Signals | null, error?: Error) => {
            if (settled) return;
            settled = true;
            if (timer) clearTimeout(timer);
            signal?.removeEventListener("abort", onAbort);
            // What the command left running in its group (`cmd &`) survives the call, as on Pi
            // (§6.3): its record stays open until the group is gone or the driver closes. Its late
            // output is drained, not streamed into a call that has returned.
            child.stdout?.removeListener("data", onData);
            child.stderr?.removeListener("data", onData);
            child.stdout?.resume();
            child.stderr?.resume();
            const group = this.live.get(pgid);
            if (group) group.running = false;
            if (error || aborted || timedOut || !killGroup(pgid, 0 as never)) this.ended(pgid);
            else this.watchBackground();
            if (error) return reject(error);
            if (aborted) return reject(new Error("aborted"));
            if (timedOut) return reject(new Error(`timeout:${timeout}`));
            resolve({ exitCode: code ?? (signalName ? 128 + (SIGNALS[signalName] ?? 0) : 1) });
          };
          child.once("error", (error) => finish(null, null, error));
          // Not `close`: a background process holding the pipes must not keep the call open.
          child.once("exit", (code, signalName) => {
            let pending = 2;
            const done = () => --pending === 0 && finish(code, signalName);
            const drain = (stream: NodeJS.ReadableStream | null) => {
              let once = false;
              const ended = () => {
                if (once) return;
                once = true;
                done();
              };
              if (!stream || (stream as any).readableEnded) return ended();
              setTimeout(ended, 100);
              stream.once("end", ended);
            };
            drain(child.stdout);
            drain(child.stderr);
          });
        }),
    };
  }
}
