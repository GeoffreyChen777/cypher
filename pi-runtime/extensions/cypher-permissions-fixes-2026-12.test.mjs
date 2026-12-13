// Permission fixes 2026-12 (docs/development/permission-fixes-2026-12.md): items found in the owner's audit log
// of 2026-12-09..11. Item 1 and 2 live in cypher-permissions.test.mjs (they use its engine); the rest here.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { spawnSync } from "node:child_process";
import { after, test } from "node:test";

import { Permissions } from "../policy/core.ts";

const scratch = realpathSync(mkdtempSync(join(tmpdir(), "cypher-fix12-")));
after(() => rmSync(scratch, { recursive: true, force: true }));
const home = join(scratch, "home");
const workspace = join(home, "Developer", "app");
const agentDir = join(home, ".cypher", "pi-runtime", "agent");
const put = (path, content = "x") => {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, content);
};
put(join(workspace, "README.md"), "# app");
put(join(agentDir, "permissions.json"), "{}");
spawnSync("git", ["init", "-q", "-b", "main", workspace]);
spawnSync("git", ["-C", workspace, "-c", "user.email=a@b", "-c", "user.name=a", "commit", "-q", "--allow-empty", "-m", "init"]);

let chats = 0;
function engine(cwd = workspace) {
  const permissions = new Permissions({ agentDir, chatId: `fix12-${++chats}`, cwd, home, landstrip: { available: true, binary: "/nonexistent/landstrip" }, scratch: [] });
  permissions.appendEntry = () => {};
  permissions.ownerWords = { messages: [{ source: "typed", text: "keep going with the work", at: 1 }], agentWritten: false };
  return permissions;
}
function otherLedger(chat, entries) {
  put(join(agentDir, "cypher-permissions", "ledger", `${chat}.jsonl`), entries.map((entry) => JSON.stringify({ chatId: chat, at: "2026-12-09T00:00:00Z", ...entry })).join("\n") + "\n");
}
const dropLedger = (chat) => rmSync(join(agentDir, "cypher-permissions", "ledger", `${chat}.jsonl`), { force: true });

test("item 4: another chat's worktree that no longer exists is nobody's work; one that exists still holds", async () => {
  const line = "head -n 30 \"$1\" > head.txt && rm \"$1\" && ls -la";
  // Control: the other chat's worktree is there, so an `rm` of an operand known only when it runs could reach it.
  const live = join(home, "worktrees", "live-heal");
  mkdirSync(live, { recursive: true });
  otherLedger("chat-live", [{ kind: "worktree", name: live }]);
  assert.equal((await engine().gateLine("bash:sandbox", line, workspace))?.id, "other-task", "an existing worktree of another chat");
  dropLedger("chat-live");
  // The audit's case: the worktree was removed long ago; its ledger line stays (the ledger is append-only).
  otherLedger("chat-gone", [{ kind: "worktree", name: join(home, "worktrees", "ios-chat2-heal") }, { kind: "path", name: join(home, "scratch", "gone.txt") }]);
  assert.equal(await engine().gateLine("bash:sandbox", line, workspace), undefined, "a worktree that is gone holds nothing");
  assert.equal(await engine().gateLine("bash:sandbox", "rm -rf ./build/$X", workspace), undefined);
  dropLedger("chat-gone");
});

test("item 5: a push names the branch its refspec names, even where Cypher can't read the repository", () => {
  // A directory git facts can't be read for (a scratch worktree, an agy cwd): no repository here.
  const bare = join(home, "scratch", "no-facts");
  mkdirSync(bare, { recursive: true });
  const permissions = engine(bare);
  const kind = (line) => permissions.assess(line, bare).kind ?? "";
  for (const line of ["git push origin main", "git push -u origin main", "git push origin HEAD:main", "git push origin refs/heads/main", "git push origin feature:refs/heads/main", "git push origin master"]) {
    assert.match(kind(line), /^publishes to (main|master)$/, line);
  }
  for (const line of ["git push -u origin cypher/sync-fixes", "git push origin HEAD:cypher/sync-fixes", "git push origin refs/heads/cypher/sync-fixes", "git push origin wip:cypher/sync-fixes"]) {
    const said = kind(line);
    assert.match(said, /cypher\/sync-fixes/, line);
    assert.doesNotMatch(said, /cannot tell|can't tell/, line);
    assert.equal(permissions.assess(line, bare).tier, "danger", `${line}: unchecked, it stays for the reviewing model`);
  }
  // A protected target by its name is publishing too.
  assert.match(kind("git push origin prod"), /prod/);
  // Only what it truly can't name stays so.
  assert.match(kind("git push origin HEAD"), /cannot tell|known only when it runs/);
  assert.match(kind("git push"), /known only when it runs/);
  // With facts, as before: the repository's own default is publishing.
  assert.match(engine().assess("git push origin main", workspace).kind ?? "", /^publishes to main$/);
});

test("item 3: the last review that found no working reviewing model is kept for Settings, and cleared by the next answer", async () => {
  const { readFileSync, existsSync } = await import("node:fs");
  const dir = join(scratch, "agent-health");
  mkdirSync(dir, { recursive: true });
  const permissions = new Permissions({ agentDir: dir, chatId: "fix12-health", cwd: workspace, home, landstrip: { available: true, binary: "/nonexistent/landstrip" }, scratch: [] });
  permissions.appendEntry = () => {};
  const health = join(dir, "cypher-permissions", "judge-health.json");
  const ctxWith = (complete) => ({ asked: [], cwd: workspace, hasUI: true, ui: { async select() { return "Deny"; }, notify() {} }, branch: () => [], complete, abort() {} });
  await permissions.requestEscalation("git commit -m wip", { label: "x" }, ctxWith(async () => { throw new Error("socket hang up"); }));
  const failed = JSON.parse(readFileSync(health, "utf8"));
  assert.equal(failed.lastFailure.cause, "error");
  assert.match(failed.lastFailure.says, /failed with an error/);
  await permissions.requestEscalation("git commit -m wip2", { label: "x" }, ctxWith(async () => '{"decision":"approve","reason":"fits"}'));
  assert.ok(!existsSync(health) || JSON.parse(readFileSync(health, "utf8")).lastFailure === undefined, "a working review clears it");
  // Audit A11: no reviewing model set up (agy's judge says so) is no error: cause `none`, asked once, nothing paused.
  let calls = 0;
  const fresh = new Permissions({ agentDir: dir, chatId: "fix12-health-none", cwd: workspace, home, landstrip: { available: true, binary: "/nonexistent/landstrip" }, scratch: [] });
  fresh.appendEntry = () => {};
  await fresh.requestEscalation("git commit -m wip3", { label: "x" }, ctxWith(async () => { calls++; throw new Error("No reviewing model is set up for this chat."); }));
  const none = JSON.parse(readFileSync(health, "utf8"));
  assert.equal(none.lastFailure.cause, "none");
  assert.match(none.lastFailure.says, /Choose one under Reviewing model/);
  assert.equal(none.pausedUntil, undefined, "not paused like a failing model");
  assert.equal(calls, 1, "a missing model is not asked twice");
});
