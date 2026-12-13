// Audit A1 (agy round 6), shared by two tests: the staged one (extensions/cypher-permissions.staged.test.mjs,
// the policy of a staged Runtime) and the one Linux CI runs with no stage (policy/nested-roots.sandbox.test.mjs,
// the source tree's policy). Test code only: packaging stages policy/*.ts, never this file.
//
// The profile must refuse exactly what the policy's write check refuses. Landstrip 0.23 anchors a write denial's
// ancestors itself, and reads an anchor pattern as a denied subtree (write roots beneath carved out): the anchors
// Cypher used to add denied everything beside a project nested in a temp dir. A write root listed inside another is
// carved out of Landstrip's anchoring, so it is folded into the outer one.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

function write(path, text) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, text);
}

/** Runs the check against the policy library in `policyDir`, sandboxed by the Landstrip binary `landstrip`. */
export async function checkNestedWriteRoots({ policyDir, landstrip }) {
  const { compilePolicy, tempDirs } = await import(join(policyDir, "sandbox.ts"));
  const { defaultConfig } = await import(join(policyDir, "config.ts"));
  const tmp = realpathSync(mkdtempSync("/tmp/cypher-a1-"));
  try {
    const project = join(tmp, "a", "b", "proj");
    write(join(project, ".env"), "SECRET=1\n");
    write(join(project, "sub", ".env"), "SECRET=2\n");
    mkdirSync(join(tmp, "a", "side"), { recursive: true });
    const envs = [join(project, ".env"), join(project, "sub", ".env")];
    const { policy } = compilePolicy({
      config: defaultConfig(), level: "standard", grants: [], roots: [project], supportDirs: [], tempDirs: tempDirs(),
      paths: { sensitiveRead: envs, sensitiveWrite: envs, protectedPaths: [], selfRoots: [], selfExceptions: [] },
    });
    const file = join(tmp, "policy.json");
    writeFileSync(file, JSON.stringify(policy));
    const run = (line) => spawnSync(landstrip, ["run", "-p", file, "--", "/bin/sh", "-c", `${line} && echo OK`], { encoding: "utf8" }).stdout.includes("OK");
    // What the policy's write check allows (temp dirs are writable), the sandbox allows.
    assert.ok(run(`date > ${join(tmp, "a", "side", "x.txt")}`), "a file beside the project, in an ancestor's other folder");
    assert.ok(run(`mkdir ${join(tmp, "a", "new")}`), "a new folder in an ancestor");
    assert.ok(run(`date > ${join(tmp, "a", "b", "y.txt")}`), "a file in the project's parent");
    assert.ok(run(`date > ${join(project, "ok.txt")} && date > ${join(project, "sub", "ok.txt")}`), "the project and its folders");
    // What the rules deny stays denied, and no ancestor of a secret moves away from under its rule.
    for (const line of [`echo x >> ${envs[0]}`, `echo x >> ${envs[1]}`, `mv ${project} ${project}-moved`, `mv ${join(project, "sub")} ${join(project, "sub2")}`, `mv ${join(tmp, "a", "b")} ${join(tmp, "a", "b2")}`, `mv ${join(tmp, "a")} ${join(tmp, "a2")}`]) {
      assert.equal(run(line), false, line);
    }
    assert.equal(readFileSync(envs[0], "utf8"), "SECRET=1\n");
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}
