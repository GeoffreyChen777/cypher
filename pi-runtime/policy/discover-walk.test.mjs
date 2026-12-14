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

// --- Audit A3 (agy round 6): the first compile sat 60 s on the home walk, and a walk cut by its timeout was
// stored as a fresh index and trusted for 10 minutes. -------------------------------------------------------

const dirent = (name, dir) => ({ name, isDirectory: () => dir });

test("A3: a home walk cut by its timeout is stored partial and never fresh; a complete one is fresh", async () => {
  const { HomeIndexCache } = await import("./discover.ts");
  const home = join(root, "a3-home");
  const tree = {
    [home]: [dirent(".ssh", true), dirent("Desktop", true)],
    [join(home, ".ssh")]: [dirent("id_ed25519", false)],
    [join(home, "Desktop")]: "hang",
  };
  const readdir = (dir) => (tree[dir] === "hang" ? new Promise(() => {}) : Promise.resolve(tree[dir] ?? []));
  mkdirSync(home, { recursive: true });
  const cut = new HomeIndexCache(join(root, "a3-index-cut.json"), home, { rg: undefined, readdir, timeoutMs: 200 });
  await cut.refresh("k", ["id_ed25519"], undefined);
  const partial = cut.read("k");
  assert.deepEqual(partial.files, [join(home, ".ssh", "id_ed25519")], "what it found is kept");
  assert.equal(partial.partial, true);
  assert.equal(cut.isFresh(partial), false, "a partial index is redone, not trusted for 10 minutes");
  const whole = new HomeIndexCache(join(root, "a3-index-whole.json"), home, { rg: undefined, readdir: (dir) => Promise.resolve(tree[dir] === "hang" ? [] : (tree[dir] ?? [])), timeoutMs: 5_000 });
  await whole.refresh("k", ["id_ed25519"], undefined);
  assert.equal(whole.read("k").partial, undefined);
  assert.equal(whole.isFresh(whole.read("k")), true);
});

// Round 7 A3, measured under launchd: opening ~/Desktop, ~/Documents and ~/Downloads blocks for good (a consent
// prompt nobody can answer), so every home index of a launchd instance was cut at 60 s and stored partial.
test("A3 (round 7): a consent folder whose listing doesn't answer is left out before the walk; the index is whole and names it", async () => {
  const { HomeIndexCache } = await import("./discover.ts");
  const home = join(root, "a3-consent-home");
  const desktop = join(home, "Desktop");
  const documents = join(home, "Documents");
  const tree = {
    [home]: [dirent(".ssh", true), dirent("Desktop", true), dirent("Documents", true)],
    [join(home, ".ssh")]: [dirent("id_ed25519", false)],
    [desktop]: "hang",
    [documents]: [dirent("id_ed25519", false)],
  };
  const readdir = (dir) => (tree[dir] === "hang" ? new Promise(() => {}) : Promise.resolve(tree[dir] ?? []));
  mkdirSync(home, { recursive: true });
  const probed = [];
  const probe = async (dir, timeoutMs) => {
    probed.push([dir, timeoutMs]);
    return tree[dir] !== "hang";
  };
  const cache = new HomeIndexCache(join(root, "a3-consent-index.json"), home, { rg: undefined, readdir, timeoutMs: 2_000, consentDirs: [desktop, documents], probe });
  const started = Date.now();
  await cache.refresh("k", ["id_ed25519"], undefined);
  const index = cache.read("k");
  assert.ok(Date.now() - started < 1_500, "the walk did not wait on the blocked folder");
  assert.equal(index.partial, undefined, "not cut: complete for every folder this process can open");
  assert.deepEqual(index.unreachable, [desktop]);
  assert.deepEqual(index.files.sort(), [join(home, ".ssh", "id_ed25519"), join(documents, "id_ed25519")].sort(), "a consent folder that answers is walked");
  assert.equal(cache.isFresh(index), true);
  assert.deepEqual(probed.map(([dir]) => dir), [desktop, documents]);
  assert.ok(probed.every(([, ms]) => ms <= 1_000), "each probe is bounded well inside the first compile's wait");
});

test("A3 (round 7): the listing probe answers for a folder it can list and not for one that isn't there; consent folders are a macOS table", async () => {
  const { probeListing, consentHomeDirs } = await import("./discover.ts");
  const dir = join(root, "a3-probe");
  mkdirSync(join(dir, "Documents"), { recursive: true });
  assert.equal(await probeListing(dir, 5_000), true);
  assert.equal(await probeListing(join(dir, "missing"), 5_000), false);
  assert.deepEqual(consentHomeDirs(dir, "darwin"), [join(dir, "Documents")], "only the folders that exist");
  assert.deepEqual(consentHomeDirs(dir, "linux"), []);
});

test("A3: the home walk never opens a repository's object store or build output (table HOME_CACHES.trees)", async () => {
  const { homeWalkSkips } = await import("./discover.ts");
  const home = join(root, "a3-prune");
  mkdirSync(home, { recursive: true });
  const opened = [];
  const tree = {
    [home]: [dirent("work", true)],
    [join(home, "work")]: [dirent(".env", false), dirent(".git", true), dirent("target", true), dirent("node_modules", true)],
    [join(home, "work", ".git")]: [dirent("objects", true), dirent("config", false)],
    [join(home, "work", ".git", "objects")]: [dirent(".env", false)],
    [join(home, "work", "target")]: [dirent("debug", true), dirent("release", true), dirent("x86_64-apple-darwin", true), dirent("notes", true)],
    [join(home, "work", "target", "debug")]: [dirent(".env", false)],
    [join(home, "work", "target", "release")]: [dirent(".env", false)],
    [join(home, "work", "target", "x86_64-apple-darwin")]: [dirent("debug", true)],
    [join(home, "work", "target", "x86_64-apple-darwin", "debug")]: [dirent(".env", false)],
    [join(home, "work", "target", "notes")]: [dirent(".env", false)],
  };
  const readdir = (dir) => {
    opened.push(dir);
    return Promise.resolve(tree[dir] ?? []);
  };
  const found = await listMatching([".env"], [home], { ...homeWalkSkips(home), readdir, timeoutMs: 5_000 });
  assert.deepEqual(found.sort(), [join(home, "work", ".env"), join(home, "work", "target", "notes", ".env")], "a target/ folder that is not build output is still walked");
  for (const pruned of [join(home, "work", ".git", "objects"), join(home, "work", "target", "debug"), join(home, "work", "target", "release"), join(home, "work", "target", "x86_64-apple-darwin", "debug"), join(home, "work", "node_modules")]) {
    assert.ok(!opened.includes(pruned), `${pruned} is never opened`);
  }
});

// Round 6 step 4, live: the stand-in this test used to ask for (`<home>/**/.env` and the like in the profile while
// the index was partial) made Landstrip walk the whole home at every launch: `/usr/bin/true` took 30.6 s under one
// such pattern against 0.5 s without (target/agy6/a3/glob-probe.sh), and a bash call sat over a minute. The
// home index is always partial on a home its walk can't finish in 60 s, so every command paid it.
test("A3: the first compile does not wait out the home walk, takes the files a cut walk found, and never asks Landstrip to walk the home", async () => {
  const { HomeIndexCache } = await import("./discover.ts");
  const { Permissions } = await import("./core.ts");
  const { compilePolicy } = await import("./sandbox.ts");
  const { defaultConfig } = await import("./config.ts");
  const home = join(root, "a3-first");
  const workspace = join(home, "Developer", "app");
  const agentDir = join(home, ".cypher", "pi-runtime", "agent");
  mkdirSync(workspace, { recursive: true });
  mkdirSync(agentDir, { recursive: true });
  const permissions = new Permissions({ agentDir, chatId: "a3-first", cwd: workspace, home, landstrip: { available: true, binary: "/nonexistent/landstrip" }, scratch: [] });
  // A walk that finds one secret, then never finishes (a listing under ~/Library waiting on consent, a huge home).
  const tree = { [home]: [dirent(".ssh", true), dirent("Library", true)], [join(home, ".ssh")]: [dirent("id_ed25519", false)], [join(home, "Library")]: "hang" };
  const readdir = (dir) => (tree[dir] === "hang" ? new Promise(() => {}) : Promise.resolve(tree[dir] ?? []));
  permissions.homeIndex = new HomeIndexCache(join(agentDir, "a3-home-index.json"), home, { rg: undefined, readdir, timeoutMs: 300 });
  permissions.firstIndexWaitMs = 2_000;
  const started = Date.now();
  const paths = await permissions.concretePaths();
  assert.ok(Date.now() - started < 5_000, `the first compile went on (${Date.now() - started} ms)`);
  const { policy } = compilePolicy({ config: defaultConfig(), level: "standard", grants: [], roots: [workspace], supportDirs: [], tempDirs: [], paths });
  const secret = join(home, ".ssh", "id_ed25519");
  assert.ok(policy.filesystem.denyRead.some((entry) => secret === entry || secret.startsWith(`${entry}/`)), `the partial index's find is denied: ${JSON.stringify(policy.filesystem.denyRead)}`);
  for (const list of ["denyRead", "denyWrite", "allowRead", "allowWrite"]) {
    const walked = policy.filesystem[list].filter((entry) => entry.includes("**"));
    assert.deepEqual(walked, [], `${list}: no pattern Landstrip would have to walk at each launch`);
  }
});
