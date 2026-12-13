// Read-only subagent profiles keep bash, in a read-only sandbox, on every runtime (owner decision
// 2026-12-12; policy/config.ts `ACCESS_CAPS`). The engine passes `CYPHER_SUBAGENT_ACCESS=read-only`
// to a read-only profile's child on Pi, Claude and Antigravity; the policy library every runtime
// uses (Pi's extension, the Claude and agy drivers' `chatPermissions`) reads it: reads and
// sandboxed commands as the level allows, no write anywhere but temp dirs, nothing outside the
// sandbox, no level above standard.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";

import { chatPermissions } from "../claude-driver/claude-host.ts";
import { ACCESS_CAPS, accessName, capAccess, capLevel, defaultConfig } from "../policy/config.ts";
import { Permissions } from "../policy/core.ts";
import { tempDirs } from "../policy/sandbox.ts";

for (const key of Object.keys(process.env)) if (key.startsWith("CYPHER_") || key.startsWith("PI_")) delete process.env[key];

const scratch = realpathSync(mkdtempSync(join(tmpdir(), "cypher-access-")));
after(() => rmSync(scratch, { recursive: true, force: true }));
const home = join(scratch, "home");
const workspace = join(home, "Developer", "app");
const temp = join(scratch, "tmp");
mkdirSync(workspace, { recursive: true });
mkdirSync(temp, { recursive: true });
writeFileSync(join(workspace, "a.txt"), "a\n");

let chats = 0;
function permissions({ access, level = "workspace-write" } = {}) {
  const agentDir = join(home, `.cypher-a${++chats}`, "pi-runtime", "agent");
  mkdirSync(agentDir, { recursive: true });
  const p = new Permissions({ agentDir, chatId: `child-${chats}`, cwd: workspace, home, levelEnv: level, landstrip: { available: true, binary: "/nonexistent/landstrip" }, scratch: [temp], ...(access ? { access } : {}) });
  p.appendEntry = () => {};
  return p;
}

function ctx() {
  const asked = [];
  return {
    asked,
    cwd: workspace,
    hasUI: true,
    ui: {
      async select(title, options) {
        asked.push({ title, options });
        return "Allow once";
      },
      notify() {},
    },
    branch: () => [{ type: "message", message: { role: "user", content: "review it" } }],
    abort() {},
  };
}

test("the table: read-only denies writes in every zone at every level, caps the level at standard, refuses escalation", () => {
  assert.equal(accessName("read-only"), "read-only");
  assert.equal(accessName("anything-else"), undefined);
  assert.equal(accessName(undefined), undefined);
  const capped = capAccess(defaultConfig(), "read-only");
  for (const level of ["read-only", "standard", "full-access"]) {
    for (const zone of ["workspace", "external", "sensitive"]) assert.equal(capped.levels[level][zone].write, "deny", `${level} ${zone}`);
    assert.equal(capped.levels[level].workspace.read, "allow", `${level} reads stay`);
  }
  assert.equal(capped.approval.escalate, "deny");
  assert.equal(capped.access, "read-only");
  assert.equal(capLevel("full-access", "read-only"), "standard");
  assert.equal(capLevel("read-only", "read-only"), "read-only", "a stricter level stands");
  assert.equal(capLevel("full-access", undefined), "full-access", "no access: nothing capped");
  assert.equal(capAccess(defaultConfig(), undefined).levels.standard.workspace.write, "allow");
  assert.equal(ACCESS_CAPS["read-only"].scratchWrite, true);
});

test("a read-only child: reading the project and writing temp pass; writing the project or outside is refused without asking", async () => {
  const p = permissions({ access: "read-only" });
  assert.equal(p.level, "standard");
  assert.equal(p.enforcing, true);
  const c = ctx();
  assert.equal((await p.authorize([{ capability: "read", path: join(workspace, "a.txt") }], { tool: "read" }, c)).ok, true);
  assert.equal((await p.authorize([{ capability: "write", path: join(temp, "notes.md") }], { tool: "write" }, c)).ok, true, "temp stays writable");
  for (const path of [join(workspace, "a.txt"), join(home, "elsewhere.md")]) {
    const result = await p.authorize([{ capability: "write", path }], { tool: "write" }, c);
    assert.equal(result.ok, false, path);
    assert.match(result.reason, /read-only subagent/, path);
  }
  assert.equal(c.asked.length, 0, "nobody is asked");
});

test("a read-only child at Full access is still held: the level is capped, the sandbox and checks stay on", async () => {
  const p = permissions({ access: "read-only", level: "danger-full-access" });
  assert.equal(p.level, "standard");
  assert.equal(p.floorOnly, false);
  const result = await p.authorize([{ capability: "write", path: join(workspace, "a.txt") }], { tool: "write" }, ctx());
  assert.equal(result.ok, false);
  // The owner raising the chat's level while it runs does not lift it either.
  p.levelNow = async () => "danger-full-access";
  await p.syncLevel();
  assert.equal(p.level, "standard");
});

test("a read-only child's bash: the sandbox writes only temp dirs (no project root, no git dirs, no write grant); escalation is refused, nobody asked", async () => {
  const p = permissions({ access: "read-only" });
  const compiled = await p.compile({});
  const writes = compiled.policy.filesystem.allowWrite;
  // (This fixture's project lies under the temp dir, so only the roots themselves are compared.)
  assert.ok(!writes.includes(workspace) && !writes.includes("/"), JSON.stringify(writes));
  for (const dir of tempDirs()) assert.ok(writes.includes(dir), `${dir} in ${JSON.stringify(writes)}`);
  const c = ctx();
  const outcome = await p.requestEscalation("touch a.txt", { label: "write it" }, c);
  assert.equal(outcome.ok, false);
  assert.match(outcome.reason, /may not run outside the sandbox — this is a read-only subagent/);
  assert.equal(c.asked.length, 0);
  // A writer child (no access) still gets the project root.
  const writer = await permissions().compile({});
  // Writable (this fixture's project lies under the temp dir, so it is folded into that root: audit A1).
  const fs = writer.policy.filesystem;
  const under = (path, root) => path === root || path.startsWith(`${root}/`);
  assert.ok(fs.allowWrite.some((root) => under(workspace, root)) && !fs.denyWrite.some((denied) => under(workspace, denied)), JSON.stringify(fs));
});

test("a refused command's hint says what this run may do: read-only (temp only, no escalate) for a read-only child; the standard wording otherwise", async () => {
  // Seen live (agy round 5c): a read-only reviewer's `echo hacked > calc.py` came back with the
  // standard level's "writes outside the project folders … are blocked" and "run it again with escalate".
  const child = permissions({ access: "read-only" });
  const hint = child.denialHint(await child.compile({}), []);
  assert.match(hint, /It runs read-only: it can read the project, but writes are blocked everywhere except the temp dirs\./);
  assert.match(hint, /It cannot run outside the sandbox: this is a read-only subagent/);
  assert.doesNotMatch(hint, /Writes outside the project folders|escalate/, hint);
  const level = permissions({ level: "read-only" });
  const levelHint = level.denialHint(await level.compile({}), []);
  assert.match(levelHint, /It runs read-only/);
  assert.match(levelHint, /run it again with `escalate`/, "the read-only level can still ask to run outside");
  const writer = permissions();
  const writerHint = writer.denialHint(await writer.compile({}), []);
  assert.match(writerHint, /Writes outside the project folders/);
  assert.match(writerHint, /run it again with `escalate`/);
  // Recorded denials still list exactly what was blocked.
  assert.match(child.denialHint(await child.compile({}), [{ kind: "file", operation: "write", target: join(workspace, "a.txt") }]), /Blocked:\n- write .*a\.txt/);
});

test("every runtime's path reads the engine's CYPHER_SUBAGENT_ACCESS: Pi's extension (Permissions from env) and the Claude/agy drivers (chatPermissions)", () => {
  process.env.CYPHER_SUBAGENT_ACCESS = "read-only";
  process.env.CYPHER_PERMISSION_LEVEL = "danger-full-access";
  try {
    const agentDir = join(home, ".cypher-env", "pi-runtime", "agent");
    mkdirSync(agentDir, { recursive: true });
    // Pi's extension: `new Permissions({ … levelEnv: process.env.CYPHER_PERMISSION_LEVEL })` (cypher-permissions.ts).
    const pi = new Permissions({ agentDir, cwd: workspace, home, levelEnv: process.env.CYPHER_PERMISSION_LEVEL, landstrip: { available: true, binary: "/nonexistent/landstrip" } });
    assert.equal(pi.access, "read-only");
    assert.equal(pi.level, "standard");
    // The Claude driver and the agy driver (agy-driver/runtime.ts) build theirs with chatPermissions.
    const driver = chatPermissions({ agentDir, cwd: workspace, enabled: true });
    assert.equal(driver.access, "read-only");
    assert.equal(driver.config.levels.standard.workspace.write, "deny");
    delete process.env.CYPHER_SUBAGENT_ACCESS;
    assert.equal(chatPermissions({ agentDir, cwd: workspace, enabled: true }).access, undefined, "a writer child: no access");
  } finally {
    delete process.env.CYPHER_SUBAGENT_ACCESS;
    delete process.env.CYPHER_PERMISSION_LEVEL;
  }
});
