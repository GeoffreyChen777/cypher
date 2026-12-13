// The sensitive-file discovery's walk WITHOUT ripgrep (policy/discover.ts `listMatching` → `walkMatching`).
// Live agy-round4 (docs/development/scan-and-todo.md): a fresh agent dir has no Pi-managed ripgrep, so the
// first sandboxed command indexes the home folder by walking it; the walk was synchronous and one
// `opendir` under ~/Library blocked in the kernel (macOS privacy consent), freezing the agy driver's
// event loop for good — every hook and tool call of the chat hung. The walk must yield to the event
// loop and give up at its timeout as the ripgrep path does.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";
import { listMatching } from "./discover.ts";

const root = mkdtempSync(join(tmpdir(), "discover-walk-"));
after(() => rmSync(root, { recursive: true, force: true }));

test("without ripgrep the walk yields to the event loop (never one synchronous sweep)", async () => {
  for (let i = 0; i < 200; i++) {
    mkdirSync(join(root, `d${i}`, "nested"), { recursive: true });
    writeFileSync(join(root, `d${i}`, "nested", i % 50 === 0 ? "id_rsa" : "notes.txt"), "x");
  }
  let done = false;
  let ticks = 0;
  const tick = () => {
    ticks++;
    if (!done) setImmediate(tick);
  };
  setImmediate(tick);
  const found = await listMatching(["id_rsa"], [root], { timeoutMs: 30_000 });
  done = true;
  assert.equal(found.length, 4, JSON.stringify(found));
  assert.ok(ticks > 0, "the event loop ran while the walk was listing directories");
});

test("without ripgrep a directory whose listing never returns costs the timeout, not the process", async () => {
  const dirent = (name, dir) => ({ name, isDirectory: () => dir });
  const tree = {
    [root]: [dirent("Library", true), dirent("work", true)],
    [join(root, "Library")]: "hang",
    [join(root, "work")]: [dirent(".env", false), dirent("keys", true)],
    [join(root, "work", "keys")]: [dirent("id_rsa", false)],
  };
  const readdir = (dir) => (tree[dir] === "hang" ? new Promise(() => {}) : Promise.resolve(tree[dir] ?? []));
  const started = Date.now();
  const found = await listMatching([".env", "id_rsa"], [root], { timeoutMs: 300, readdir });
  assert.deepEqual(found.sort(), [join(root, "work", ".env"), join(root, "work", "keys", "id_rsa")]);
  assert.ok(Date.now() - started < 5_000, `gave up at its timeout (${Date.now() - started} ms)`);
  // A blocked listing holds its own slot only: what comes after it in the walk is still found.
  // Seen live (docs/development/scan-and-todo.md): depth-first and one listing at a time, a launchd
  // dev instance's home index came back empty, the walk waiting out its timeout on one folder
  // before it ever reached ~/.ssh.
  const home = {
    [root]: [dirent(".ssh", true), dirent("Desktop", true), dirent("Documents", true), dirent("Library", true)],
    [join(root, ".ssh")]: [dirent("id_ed25519", false)],
    [join(root, "Desktop")]: "hang",
    [join(root, "Documents")]: "hang",
    [join(root, "Library")]: [dirent("Application Support", true)],
    [join(root, "Library", "Application Support")]: [dirent("tool", true)],
    [join(root, "Library", "Application Support", "tool")]: [dirent(".env", false)],
  };
  const homeReaddir = (dir) => (home[dir] === "hang" ? new Promise(() => {}) : Promise.resolve(home[dir] ?? []));
  const atHome = await listMatching([".env", "id_ed25519"], [root], { timeoutMs: 300, readdir: homeReaddir });
  assert.deepEqual(atHome.sort(), [join(root, ".ssh", "id_ed25519"), join(root, "Library", "Application Support", "tool", ".env")]);
  // An abort ends it as well.
  const controller = new AbortController();
  const pending = listMatching(["id_rsa"], [root], { readdir: () => new Promise(() => {}), signal: controller.signal });
  controller.abort();
  assert.deepEqual(await pending, []);
});
