// Audit A1 (agy round 6) with no staged Runtime: the source tree's policy, sandboxed by a real Landstrip.
// Linux CI runs this (job "runtime-sandbox-linux") so the nested write-root folding is proven on Linux, not
// only on macOS. Landstrip comes from CYPHER_LANDSTRIP_MODULES (a node_modules holding @landstrip/landstrip,
// installed by that job alone) or from pi-runtime/node_modules. With no working sandbox the test is skipped,
// unless CYPHER_REQUIRE_SANDBOX=1 (CI), where that is a failure: a skip would prove nothing.
//
//   CYPHER_REQUIRE_SANDBOX=1 node --test pi-runtime/policy/nested-roots.sandbox.test.mjs
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { checkNestedWriteRoots } from "./nested-roots-check.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const modules = process.env.CYPHER_LANDSTRIP_MODULES || join(here, "..", "node_modules");
const required = process.env.CYPHER_REQUIRE_SANDBOX === "1";

function landstripBinary() {
  const pkg = join(modules, "@landstrip", "landstrip", "package.json");
  if (!existsSync(pkg)) return { why: `no @landstrip/landstrip under ${modules}` };
  try {
    return { path: createRequire(pkg)("@landstrip/landstrip").binaryPath() };
  } catch (error) {
    return { why: `@landstrip/landstrip has no binary for ${process.platform}-${process.arch}: ${error.message}` };
  }
}

const found = landstripBinary();
const doctor = found.path ? spawnSync(found.path, ["doctor"], { encoding: "utf8" }) : undefined;
const why = found.why ?? (doctor.status === 0 && doctor.stdout.includes('"ok":true') ? undefined : `Landstrip cannot sandbox on this host: ${doctor.stdout || doctor.stderr}`);

test("CI has a working sandbox (CYPHER_REQUIRE_SANDBOX=1)", { skip: required ? false : "not required here" }, () => {
  assert.equal(why, undefined, why);
});

test("nested write roots (source policy, real Landstrip): files beside a nested project stay writable, secrets and every ancestor's rename stay refused", { skip: why ?? false }, async () => {
  await checkNestedWriteRoots({ policyDir: here, landstrip: found.path });
});
