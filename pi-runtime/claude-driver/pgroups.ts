/**
 * Process ownership for the Claude runtime's `bash` (docs/design/runtimes.md §6.3): every
 * command runs in a new process group (a detached spawn: pgid = the shell's pid), and the
 * group is recorded in the chat's pid file so the engine can sweep it if the driver dies.
 *
 * Pid file (the contract with crates/harness/src/claude/): the path is `CYPHER_CLAUDE_PID_FILE`
 * (set by Rust per chat; unset, e.g. in unit tests, a file under os.tmpdir()). Append-only, one
 * `appendFileSync` per JSON line:
 *   {"op":"spawn","pgid":<int>,"pid":<int>,"startMs":<epoch ms>,"toolUseId":"toolu_…","chatId":"…"|null}
 *   {"op":"exit","pgid":<int>}   once the group's leader exited and the driver killed what was left of it.
 * Rust sweeps every spawned-but-not-exited pgid on driver exit and at engine boot (checking the
 * pid's start time against startMs). The driver itself kills its live groups on interrupt, a
 * call's abort and close, and reports those as a `reaped` frame.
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
  private live = new Map<number, { toolUseId: string }>();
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

  /** Kill every live group (interrupt, close): SIGKILL to the whole group, reported as `reaped`. */
  reapAll(): Reaped[] {
    const reaped: Reaped[] = [];
    for (const [pgid, { toolUseId }] of this.live) if (killGroup(pgid, "SIGKILL")) reaped.push({ pgid, toolUseId, signal: "SIGKILL" });
    if (reaped.length) this.onReaped(reaped);
    return reaped;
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
          this.live.set(pgid, { toolUseId });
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
            // What the command left running in its group goes with it (§6.3), then the record closes.
            killGroup(pgid, "SIGKILL");
            this.live.delete(pgid);
            this.record({ op: "exit", pgid });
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
