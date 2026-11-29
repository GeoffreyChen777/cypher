// JSONL logger: every line carries wall-clock ms (`t`), ISO time and ms since logger start (`dt`).
import { appendFileSync, mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { homedir } from "node:os";

export const LOG_ROOT = process.env.RR_LOG_ROOT ?? join(homedir(), ".cypher-development/runtime-redesign");
export const WORK_DIR = join(LOG_ROOT, "work");

export class JsonlLog {
  readonly path: string;
  readonly t0 = Date.now();
  constructor(name: string) {
    const stamp = new Date().toISOString().replace(/[:.]/g, "-");
    this.path = join(LOG_ROOT, name, `${stamp}.jsonl`);
    mkdirSync(dirname(this.path), { recursive: true });
  }
  write(kind: string, data: unknown = {}) {
    const t = Date.now();
    const line = JSON.stringify({ t, iso: new Date(t).toISOString(), dt: t - this.t0, kind, data });
    appendFileSync(this.path, line + "\n");
  }
  /** Also print a short human line to stdout. */
  note(msg: string, data: unknown = {}) {
    this.write("note", { msg, ...((data as object) ?? {}) });
    console.log(`[${((Date.now() - this.t0) / 1000).toFixed(2)}s] ${msg}`);
  }
}
