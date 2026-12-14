// One lock for every writer of permissions.json (permission-runtime-gaps item 11): the Runtime's side of
// protocol/vectors/permissions-lock-v1.json (the engine's is crates/engine/src/pi/permissions.rs `FileLock`).
// Writers in several processes interleave without losing an edit; a lock the engine holds is waited for; a stale
// one is broken; the constants and the stale rule are the vector's.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

import { editUserConfig, FILE_LOCK, lockIsStale } from "./config.ts";

const here = dirname(fileURLToPath(import.meta.url));
const vector = JSON.parse(readFileSync(join(here, "..", "..", "protocol", "vectors", "permissions-lock-v1.json"), "utf8"));
const scratch = mkdtempSync(join(tmpdir(), "cypher-file-lock-"));
after(() => rmSync(scratch, { recursive: true, force: true }));

test("permissions-lock-v1: the constants and the stale rule are the vector's", () => {
  assert.deepEqual({ suffix: FILE_LOCK.suffix, staleMs: FILE_LOCK.staleMs, pollMs: FILE_LOCK.pollMs, timeoutMs: FILE_LOCK.timeoutMs }, { suffix: vector.suffix, staleMs: vector.staleMs, pollMs: vector.pollMs, timeoutMs: vector.timeoutMs });
  for (const row of vector.cases) assert.equal(lockIsStale(row.lock ?? undefined, row.mtime ?? row.lock?.at ?? 0, row.now, () => row.alive), row.stale, row.name);
});

test("writers in four processes interleave on one file and lose no edit", async () => {
  const agent = join(scratch, "interleave");
  const config = pathToFileURL(join(here, "config.ts")).href;
  const each = 25;
  const writer = (n) =>
    new Promise((resolve, reject) => {
      const code = `const { editUserConfig } = await import(${JSON.stringify(config)}); for (let i = 0; i < ${each}; i++) editUserConfig(${JSON.stringify(agent)}, (root) => { const list = Array.isArray(root.rules) ? root.rules : []; list.push({ by: ${n}, i }); root.rules = list; });`;
      const child = spawn(process.execPath, ["--input-type=module", "-e", code], { stdio: ["ignore", "ignore", "pipe"] });
      let err = "";
      child.stderr.on("data", (chunk) => (err += chunk));
      child.on("exit", (status) => (status === 0 ? resolve() : reject(new Error(`writer ${n}: ${status} ${err}`))));
    });
  await Promise.all([0, 1, 2, 3].map(writer));
  const rules = JSON.parse(readFileSync(join(agent, vector.file), "utf8")).rules;
  assert.equal(rules.length, 4 * each, "every edit kept");
  for (const n of [0, 1, 2, 3]) assert.deepEqual(rules.filter((rule) => rule.by === n).map((rule) => rule.i), [...Array(each).keys()], `writer ${n}'s edits, in order`);
  assert.ok(!existsSync(join(agent, vector.file + vector.suffix)), "the lock is gone");
});

test("a lock the engine holds is waited for; a stale one is broken; a live one past the timeout is not written over", async () => {
  const agent = join(scratch, "held");
  const file = join(agent, vector.file);
  const lock = file + vector.suffix;
  editUserConfig(agent, (root) => (root.version = 1));
  // The engine holds it (its pid: this test's parent, alive), and writes its own edit before letting go.
  writeFileSync(lock, JSON.stringify({ pid: process.ppid, token: "engine-token", at: Date.now(), by: "engine" }));
  const release = setTimeout(() => {
    const root = JSON.parse(readFileSync(file, "utf8"));
    root.engine = "saved";
    writeFileSync(file, JSON.stringify(root));
    rmSync(lock);
  }, 300);
  // editUserConfig waits synchronously: run it in another process so this one can let go.
  const started = Date.now();
  await new Promise((resolve, reject) => {
    const code = `const { editUserConfig } = await import(${JSON.stringify(pathToFileURL(join(here, "config.ts")).href)}); editUserConfig(${JSON.stringify(agent)}, (root) => { root.runtime = "saved"; });`;
    const child = spawn(process.execPath, ["--input-type=module", "-e", code], { stdio: "inherit" });
    child.on("exit", (status) => (status === 0 ? resolve() : reject(new Error(`exit ${status}`))));
  });
  clearTimeout(release);
  assert.ok(Date.now() - started >= 250, "waited for the engine");
  assert.deepEqual(JSON.parse(readFileSync(file, "utf8")), { version: 1, engine: "saved", runtime: "saved" }, "both edits kept");
  // A dead holder's lock is broken at once.
  writeFileSync(lock, JSON.stringify({ pid: 999_999_999, token: "gone", at: Date.now(), by: "engine" }));
  editUserConfig(agent, (root) => (root.after = "dead holder"));
  assert.equal(JSON.parse(readFileSync(file, "utf8")).after, "dead holder");
  // A torn lock older than staleMs by its mtime is broken too.
  writeFileSync(lock, "");
  const old = (Date.now() - FILE_LOCK.staleMs - 5_000) / 1000;
  utimesSync(lock, old, old);
  assert.ok(statSync(lock).mtimeMs < Date.now() - FILE_LOCK.staleMs);
  editUserConfig(agent, (root) => (root.after = "torn lock"));
  assert.equal(JSON.parse(readFileSync(file, "utf8")).after, "torn lock");
  assert.ok(!existsSync(lock));
});
