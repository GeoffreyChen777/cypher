// ripgrep before the first sensitive-file index (policy/discover.ts `ripgrepFor`, core.ts `concretePaths`).
// An engine started by launchd has no ripgrep on PATH, and a fresh agent dir has no Pi-managed one, so the
// first home index was built by the walk without ripgrep, where some folder listings block until its 60 s
// cap (docs/development/scan-and-todo.md, live). The hosts now pass Pi's own tool fetch (`piRipgrepFetch`,
// Pi's `ensureTool("rg")`): it starts when the chat's Permissions are made, and the first index waits for
// it, so the index is ripgrep's from the start.
import assert from "node:assert/strict";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { after, afterEach, test } from "node:test";
import { findRipgrep, listMatching, piRipgrepFetch, resetRipgrepCache, resetRipgrepFetches, ripgrepFor } from "./discover.ts";
import { Permissions } from "./core.ts";

const scratch = realpathSync(mkdtempSync(join(tmpdir(), "ripgrep-fetch-")));
after(() => rmSync(scratch, { recursive: true, force: true }));

// A real ripgrep to "install" (Pi's managed one on this machine, or one on PATH), found before PATH is narrowed.
resetRipgrepCache();
const realRg = findRipgrep(join(homedir(), ".cypher", "pi-runtime", "agent")) ?? findRipgrep(process.env.PI_CODING_AGENT_DIR);
resetRipgrepCache();

// As under launchd: a PATH with no ripgrep on it.
const savedPath = process.env.PATH;
process.env.PATH = "/usr/bin:/bin:/usr/sbin:/sbin";
after(() => {
  process.env.PATH = savedPath;
});
afterEach(() => {
  resetRipgrepCache();
  resetRipgrepFetches();
});

let count = 0;
function fresh() {
  const dir = join(scratch, `case-${++count}`);
  const home = join(dir, "home");
  const workspace = join(home, "app");
  const agentDir = join(dir, "agent");
  mkdirSync(workspace, { recursive: true });
  mkdirSync(join(home, ".ssh"), { recursive: true });
  writeFileSync(join(home, ".ssh", "id_ed25519"), "KEY");
  mkdirSync(join(home, "proj"), { recursive: true });
  writeFileSync(join(home, "proj", ".env"), "SECRET=1");
  mkdirSync(agentDir, { recursive: true });
  return { dir, home, workspace, agentDir, log: join(dir, "rg-calls.log") };
}

/** What Pi's ensureTool does, in small: put `rg` into `<agentDir>/bin` (a wrapper that logs each run), after `delayMs`. */
function installer({ agentDir, log }, delayMs = 0) {
  const calls = [];
  const fetch = async () => {
    calls.push(Date.now());
    await new Promise((resolve) => setTimeout(resolve, delayMs));
    mkdirSync(join(agentDir, "bin"), { recursive: true });
    const rg = join(agentDir, "bin", "rg");
    writeFileSync(rg, `#!/bin/sh\nprintf '%s\\n' "$*" >> '${log}'\nexec '${realRg}' "$@"\n`);
    chmodSync(rg, 0o755);
    return rg;
  };
  return { fetch, calls };
}

function permissionsFor(c, fetchRipgrep) {
  return new Permissions({ agentDir: c.agentDir, chatId: "chat-a", cwd: c.workspace, home: c.home, landstrip: { available: true, binary: "/nonexistent/landstrip" }, scratch: [], fetchRipgrep });
}

function homeIndex(c) {
  return JSON.parse(readFileSync(join(c.agentDir, "cypher-permissions", "home-index.json"), "utf8"));
}

test("no ripgrep on PATH here (as under launchd)", () => {
  assert.equal(findRipgrep(undefined), undefined);
});

test("a fresh agent dir: Pi's fetch starts with the chat's Permissions, and the first home index is ripgrep's", async (t) => {
  if (!realRg) return t.skip("no ripgrep on this machine to install");
  const c = fresh();
  const { fetch, calls } = installer(c, 300);
  const permissions = permissionsFor(c, fetch);
  assert.equal(calls.length, 1, "started when the Permissions were made, before any command");
  assert.ok(!existsSync(join(c.agentDir, "cypher-permissions", "home-index.json")), "no index yet");
  const paths = await permissions.concretePaths();
  assert.ok(paths.sensitiveRead.includes(join(c.home, ".ssh", "id_ed25519")), "the key is denied");
  assert.ok(paths.sensitiveRead.includes(join(c.home, "proj", ".env")));
  const runs = readFileSync(c.log, "utf8").trim().split("\n");
  assert.ok(runs.some((line) => line.endsWith(`-- ${c.home}`)), `the home index ran ripgrep over the home: ${runs.join(" | ")}`);
  assert.ok(homeIndex(c).files.includes(join(c.home, ".ssh", "id_ed25519")));
  await permissions.concretePaths();
  assert.equal(calls.length, 1, "fetched once");
});

test("a fetch that fails (offline): the walk without ripgrep, and no second try in this process", async () => {
  const c = fresh();
  const calls = [];
  const fetch = async () => {
    calls.push(1);
    throw new Error("offline");
  };
  const permissions = permissionsFor(c, fetch);
  const paths = await permissions.concretePaths();
  assert.ok(paths.sensitiveRead.includes(join(c.home, ".ssh", "id_ed25519")), "the walk still finds the key");
  assert.ok(!existsSync(c.log), "no ripgrep ran");
  permissionsFor(c, fetch);
  await permissions.concretePaths();
  assert.equal(calls.length, 1);
});

test("a fetch that hangs costs at most the wait, then the walk; a later call gets it once it lands", async (t) => {
  if (!realRg) return t.skip("no ripgrep on this machine to install");
  const c = fresh();
  let land;
  const landed = new Promise((resolve) => (land = resolve));
  const { fetch: install } = installer(c);
  const fetch = async () => {
    await landed;
    return install();
  };
  const started = Date.now();
  assert.equal(await ripgrepFor(c.agentDir, fetch, 150), undefined);
  assert.ok(Date.now() - started < 2000, "bounded by the wait");
  land();
  const rg = await ripgrepFor(c.agentDir, fetch, 5000);
  assert.equal(rg, join(c.agentDir, "bin", "rg"));
  assert.equal(findRipgrep(c.agentDir), rg, "and the cache now names it");
});

test("ripgrep already in the agent dir: no fetch", async (t) => {
  if (!realRg) return t.skip("no ripgrep on this machine to install");
  const c = fresh();
  await installer(c).fetch();
  const calls = [];
  const permissions = permissionsFor(c, async () => {
    calls.push(1);
    return undefined;
  });
  await permissions.concretePaths();
  assert.equal(calls.length, 0);
  assert.ok(existsSync(c.log), "ripgrep ran");
});

test("no fetch without a sandbox (permission control off): nothing is downloaded for nothing", () => {
  const c = fresh();
  const calls = [];
  new Permissions({ agentDir: c.agentDir, chatId: "chat-a", cwd: c.workspace, home: c.home, landstrip: { available: false }, scratch: [], fetchRipgrep: async () => calls.push(1) });
  assert.equal(calls.length, 0);
});

test("a ripgrep that never exits (a listing that blocks): the paths it printed are kept at the timeout, line-buffered", async (t) => {
  if (!realRg) return t.skip("no ripgrep on this machine to wrap");
  const c = fresh();
  // Real ripgrep, then a process that holds the pipe open as a blocked ripgrep does, until the timeout stops it.
  const wrapper = join(c.dir, "rg-then-hang");
  writeFileSync(wrapper, `#!/bin/sh\nprintf '%s\\n' "$*" >> '${c.log}'\n'${realRg}' "$@"\nexec sleep 30\n`);
  chmodSync(wrapper, 0o755);
  const started = Date.now();
  const found = await listMatching(["id_ed25519*", ".env"], [c.home], { rg: wrapper, skipDirs: [], timeoutMs: 1500 });
  assert.ok(Date.now() - started < 10_000, "stopped at the timeout");
  assert.deepEqual(found.sort(), [join(c.home, ".ssh", "id_ed25519"), join(c.home, "proj", ".env")]);
  assert.match(readFileSync(c.log, "utf8"), /(^| )--line-buffered( |$)/, "each path reaches the pipe as it is found");
});

test("piRipgrepFetch: Pi's tool manager in the package dir, ensureTool(\"rg\"); none without one", async () => {
  assert.equal(piRipgrepFetch(""), undefined);
  assert.equal(piRipgrepFetch(join(scratch, "no-pi")), undefined);
  const pkg = join(scratch, "fake-pi");
  mkdirSync(join(pkg, "dist", "utils"), { recursive: true });
  const record = join(scratch, "ensure-tool.log");
  writeFileSync(
    join(pkg, "dist", "utils", "tools-manager.js"),
    `import { appendFileSync } from "node:fs";\nexport async function ensureTool(tool, onStatus) { appendFileSync(${JSON.stringify(record)}, tool + "\\n"); onStatus?.({ type: "info", message: "test status" }); return "/x/bin/rg"; }\n`,
  );
  const fetch = piRipgrepFetch(pkg);
  assert.equal(typeof fetch, "function");
  assert.equal(await fetch(), "/x/bin/rg");
  assert.equal(readFileSync(record, "utf8"), "rg\n");
});
