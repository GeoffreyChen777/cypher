// The home index never walks into the folders macOS guards with privacy consent (policy/protected-home.ts),
// on either walk: ripgrep's and the walk without it. Everything else stays found: the ordinary sensitive
// files of a home directory (keys, cloud credentials, project .env files), also below folders that merely
// share a protected folder's name somewhere else.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync, realpathSync } from "node:fs";
import { readdir } from "node:fs/promises";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";
import { findRipgrep, homeWalkSkips, listMatching, protectedHomeDirs, resetRipgrepCache } from "./discover.ts";
import { PROTECTED_HOME_FOLDERS } from "./protected-home.ts";

const home = realpathSync(mkdtempSync(join(tmpdir(), "protected-home-")));
after(() => rmSync(home, { recursive: true, force: true }));

const GLOBS = ["id_rsa", ".env", "credentials"];

function put(relative) {
  const path = join(home, relative);
  mkdirSync(join(path, ".."), { recursive: true });
  writeFileSync(path, "x");
  return path;
}

// One secret-looking file inside every protected folder, a level down as real data would be.
const hidden = PROTECTED_HOME_FOLDERS.flatMap((row) => [put(join(row.path, "inner", "id_rsa")), put(join(row.path, ".env"))]);
// Caches are left out as well (`Library/Caches` is a folder with a `/`: ripgrep used to ignore it).
hidden.push(put("Library/Caches/com.example/.env"), put("proj/node_modules/pkg/.env"));
const expected = [
  put(".ssh/id_rsa"),
  put(".aws/credentials"),
  put("proj/.env"),
  put("Documents/work/.env"),
  put("Library/Application Support/SomeTool/credentials"),
  // A protected folder's name elsewhere is not the protected folder.
  put("proj/Library/Mail/.env"),
  put("proj/Library/Containers/id_rsa"),
].sort();

function rg() {
  resetRipgrepCache();
  return findRipgrep(join(homedir(), ".cypher", "pi-runtime", "agent")) ?? findRipgrep(process.env.PI_CODING_AGENT_DIR);
}

test("the table: home-relative folders inside Library, the Photos library or the media libraries, never a folder people keep their own files in", () => {
  assert.ok(PROTECTED_HOME_FOLDERS.length >= 15);
  const paths = new Set();
  for (const row of PROTECTED_HOME_FOLDERS) {
    assert.ok(!row.path.startsWith("/") && !row.path.includes(".."), row.path);
    assert.ok(row.path.startsWith("Library/") || row.path.endsWith(".photoslibrary") || ["Music/Music", "Movies/TV"].includes(row.path), row.path);
    assert.ok(!paths.has(row.path), `listed once: ${row.path}`);
    paths.add(row.path);
  }
  for (const own of [".ssh", ".aws", ".config", "Desktop", "Documents", "Downloads", "Music", "Movies", "Library", "Library/Application Support", "Library/Preferences", "Library/Keychains"]) {
    assert.ok(!paths.has(own), `${own} stays walked`);
  }
  assert.deepEqual(protectedHomeDirs("/h").slice(0, 1), ["/h/Library/Mail"]);
});

test("without ripgrep: protected folders are never listed; ordinary sensitive files are all found", async () => {
  const listed = [];
  const list = (dir) => {
    listed.push(dir);
    return readdir(dir, { withFileTypes: true });
  };
  const found = await listMatching(GLOBS, [home], { ...homeWalkSkips(home), timeoutMs: 30_000, readdir: list });
  assert.deepEqual(found.sort(), expected);
  for (const dir of protectedHomeDirs(home)) assert.ok(!listed.includes(dir), `never listed: ${dir}`);
});

test("with ripgrep: the same result from the same table", async (t) => {
  const binary = rg();
  if (!binary) return t.skip("no ripgrep on this machine (Pi's managed rg or PATH)");
  const found = await listMatching(GLOBS, [home], { rg: binary, ...homeWalkSkips(home), timeoutMs: 30_000 });
  assert.deepEqual(found.sort(), expected);
  for (const path of hidden) assert.ok(!found.includes(path), path);
});

test("any walk under a home directory leaves its protected folders out by default; a root inside one is not walked", async (t) => {
  // Default skipDirs come from the real home directory; a workspace root is walked whole otherwise.
  const plain = await listMatching(GLOBS, [home], { timeoutMs: 30_000 });
  assert.ok(plain.includes(join(home, "Library", "Mail", ".env")), "the fake home is not the real one: nothing is skipped");
  const skipDirs = protectedHomeDirs(home);
  for (const options of [{}, { rg: rg() }]) {
    if ("rg" in options && !options.rg) continue;
    assert.deepEqual(await listMatching(GLOBS, [join(home, "Library", "Mail")], { ...options, skipDirs, timeoutMs: 30_000 }), []);
    const found = await listMatching(GLOBS, [join(home, "Library")], { ...options, skipDirs, timeoutMs: 30_000 });
    assert.deepEqual(found.sort(), [join(home, "Library", "Application Support", "SomeTool", "credentials"), join(home, "Library", "Caches", "com.example", ".env")]);
  }
  t.diagnostic(`ripgrep: ${rg() ?? "none"}`);
});

test("a protected folder whose name holds glob characters is still matched literally by ripgrep", async (t) => {
  const binary = rg();
  if (!binary) return t.skip("no ripgrep");
  const odd = join(home, "odd", "Mail [x] {y}*");
  mkdirSync(odd, { recursive: true });
  writeFileSync(join(odd, ".env"), "x");
  writeFileSync(join(home, "odd", ".env"), "x");
  const found = await listMatching([".env"], [join(home, "odd")], { rg: binary, skipDirs: [odd], timeoutMs: 30_000 });
  assert.deepEqual(found, [join(home, "odd", ".env")]);
});
