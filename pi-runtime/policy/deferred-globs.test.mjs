// Deferred sensitive patterns (policy/core.ts `concretePaths`): an absolute pattern with a `**` inside
// (`<base>/*/keys/**/*.pem`) is resolved by listing `relative(base, pattern)` under `base`. ripgrep anchors a
// glob that contains a `/` to its own working directory, not to the roots it is given, so on the ripgrep
// path such a glob matched nothing unless it started with `**` (docs/development/scan-and-todo.md, the same
// bug as the home index's `Library/Caches` exclusion). Both walks must find the same files, from any cwd.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";
import { expandAbsolute, findRipgrep, listMatching, resetRipgrepCache } from "./discover.ts";
import { Permissions } from "./core.ts";

const scratch = realpathSync(mkdtempSync(join(tmpdir(), "deferred-globs-")));
after(() => rmSync(scratch, { recursive: true, force: true }));

function put(path) {
  mkdirSync(join(path, ".."), { recursive: true });
  writeFileSync(path, "x");
  return path;
}

const base = join(scratch, "vault 1");
const found = {
  star: put(join(base, "prod", "keys", "a.pem")),
  deep: put(join(base, "prod", "keys", "old", "b.pem")),
  other: put(join(base, "dev", "keys", "c.pem")),
};
put(join(base, "top.pem"));
put(join(base, "prod", "notes.pem"));
put(join(base, "prod", "keys", "readme.md"));

function rg() {
  resetRipgrepCache();
  return findRipgrep(join(homedir(), ".cypher", "pi-runtime", "agent")) ?? findRipgrep(process.env.PI_CODING_AGENT_DIR);
}

const CASES = [
  { pattern: `${base}/*/keys/**/*.pem`, expected: [found.star, found.deep, found.other] },
  { pattern: `${base}/prod/**/*.pem`, expected: [found.star, found.deep, join(base, "prod", "notes.pem")] },
  { pattern: `${base}/p*/**/old/*.pem`, expected: [found.deep] },
];

test("deferred globs: ripgrep finds what the walk without it finds, from a working directory that is not the base", async (t) => {
  const binary = rg();
  if (!binary) return t.skip("no ripgrep on this machine (Pi's managed rg or PATH)");
  assert.notEqual(process.cwd(), base);
  for (const { pattern, expected } of CASES) {
    const { deferred } = expandAbsolute(pattern, false);
    assert.ok(deferred, `${pattern} is deferred`);
    assert.ok(deferred.glob.includes("/"), `${deferred.glob} has a slash (the anchored case)`);
    const walked = await listMatching([deferred.glob], [deferred.base], { timeoutMs: 30_000 });
    const withRg = await listMatching([deferred.glob], [deferred.base], { rg: binary, timeoutMs: 30_000 });
    assert.deepEqual(walked.sort(), [...expected].sort(), `walk: ${pattern}`);
    assert.deepEqual(withRg.sort(), [...expected].sort(), `ripgrep: ${pattern}`);
  }
});

test("a root whose name has glob characters: a glob with a `/` under it is matched below that root, literally", async (t) => {
  const binary = rg();
  if (!binary) return t.skip("no ripgrep on this machine (Pi's managed rg or PATH)");
  const odd = join(scratch, "odd [x] {y}*");
  const key = put(join(odd, "keys", "k.pem"));
  put(join(scratch, "odd x y", "keys", "k.pem"));
  for (const options of [{}, { rg: binary }]) {
    const found = await listMatching(["keys/*.pem"], [odd], { ...options, timeoutMs: 30_000 });
    assert.deepEqual(found, [key], options.rg ? "ripgrep" : "walk");
  }
});

test("deferred globs through concretePaths (ripgrep in the agent dir): a user's `*/keys/**/*.pem` pattern is denied file by file", async (t) => {
  const binary = rg();
  if (!binary) return t.skip("no ripgrep on this machine (Pi's managed rg or PATH)");
  const home = join(scratch, "home");
  const workspace = join(home, "app");
  mkdirSync(workspace, { recursive: true });
  const agentDir = join(scratch, "agent");
  mkdirSync(join(agentDir, "bin"), { recursive: true });
  symlinkSync(binary, join(agentDir, "bin", "rg"));
  writeFileSync(join(agentDir, "permissions.json"), JSON.stringify({ enabled: true, sensitive: [CASES[0].pattern] }));
  resetRipgrepCache();
  try {
    const permissions = new Permissions({ agentDir, chatId: "chat-a", cwd: workspace, home, landstrip: { available: true, binary: "/nonexistent/landstrip" }, scratch: [] });
    const paths = await permissions.concretePaths();
    for (const file of CASES[0].expected) assert.ok(paths.sensitiveRead.includes(file), `denied: ${file}`);
    assert.ok(!paths.sensitiveRead.includes(join(base, "top.pem")), "outside the pattern");
  } finally {
    resetRipgrepCache();
  }
});
