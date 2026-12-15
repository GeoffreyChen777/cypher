// Unit tests for policy/resolve.ts Dirent walk, policy/paths.ts withMatchCache, and single-assess
// reuse across decideCommand -> checkCommand / gateLine / requestEscalation.
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";

import { Permissions } from "./core.ts";
import { decideCommand } from "./decide.ts";
import { PathContext } from "./paths.ts";
import { existingMatches } from "./resolve.ts";

const scratch = realpathSync.native(mkdtempSync(join(tmpdir(), "policy-assess-cache-")));
after(() => rmSync(scratch, { recursive: true, force: true }));

test("existingMatches traverses nested directories and directory symlinks via Dirent", () => {
  const root = join(scratch, "tree");
  const realTarget = join(scratch, "linked-dir");
  mkdirSync(join(root, "a", "b"), { recursive: true });
  mkdirSync(join(realTarget, "extensions"), { recursive: true });
  writeFileSync(join(root, "a", "b", "target.txt"), "hi");
  writeFileSync(join(realTarget, "extensions", "cypher-permissions.ts"), "export {};");
  symlinkSync(realTarget, join(root, "link-to-dir"));

  const m1 = existingMatches(`${root}/**/target.txt`);
  assert.deepEqual(m1.paths, [realpathSync.native(join(root, "a", "b", "target.txt"))]);
  assert.equal(m1.complete, true);

  const m2 = existingMatches(`${root}/**/extensions/cypher-permissions.ts`);
  assert.deepEqual(m2.paths, [realpathSync.native(join(realTarget, "extensions", "cypher-permissions.ts"))]);
});

test("PathContext.withMatchCache detects newly created permission-system targets across calls and stays accurate inside one call", () => {
  const base = join(scratch, "ps-root");
  const target = join(scratch, "victim");
  mkdirSync(join(base, "v1"), { recursive: true });
  mkdirSync(target, { recursive: true });

  const ctx = new PathContext({
    roots: [scratch],
    sensitive: [],
    protectedPatterns: [],
    self: [],
    writableSupport: [],
    permissionSystem: [`${base}/**/extensions/cypher-permissions/**`],
  });

  // Before the symlink exists, deleting `target` does not hold any permission-system file.
  const before = ctx.withMatchCache(() => ctx.classifyPattern(target, { subtree: true }));
  assert.equal(before.permissionSystem, undefined);

  // Create a symlink inside `base/v1/extensions/cypher-permissions` pointing into `target`.
  mkdirSync(join(base, "v1", "extensions"), { recursive: true });
  symlinkSync(target, join(base, "v1", "extensions", "cypher-permissions"));

  // Next call sees the newly created symlink immediately (no cross-call staleness!).
  const afterCreate = ctx.withMatchCache(() => ctx.classifyPattern(target, { subtree: true }));
  assert.ok(afterCreate.permissionSystem, "newly symlinked permission-system target must be detected");
});

test("decideCommand + requestEscalation assesses a multi-operand rm command once instead of re-assessing 4-6 times", async () => {
  const agentDir = join(scratch, "agent");
  const workDir = join(scratch, "work");
  mkdirSync(agentDir, { recursive: true });
  mkdirSync(workDir, { recursive: true });
  const perms = new Permissions({ agentDir, cwd: workDir, enabled: true });
  perms.reload(workDir, []);

  let assessCalls = 0;
  const origAssess = perms.assess.bind(perms);
  perms.assess = (...args) => {
    assessCalls++;
    return origAssess(...args);
  };

  const host = {
    toolCallId: "t1",
    cwd: workDir,
    hasUI: true,
    requester: { runtime: "Antigravity" },
    branch: () => [],
    complete: async () => JSON.stringify({ decision: "approve", reason: "safe temp cleanup" }),
    ui: {
      async select() {
        return "Run once";
      },
      notify() {},
    },
  };

  const cmd = "rm -rf /tmp/nonexistent-a /tmp/nonexistent-b /tmp/nonexistent-c /tmp/nonexistent-d /tmp/nonexistent-e";
  const decision = await decideCommand(perms, cmd, workDir, { label: "Clean temps", reason: "cleanup" }, [], () => host);
  assert.equal(decision.ok, true);
  assert.equal(assessCalls, 1, `expected 1 assess() call, got ${assessCalls}`);
});
