// The Linux CI job "runtime-sandbox-linux" on GitHub's stock Ubuntu runners, where AppArmor restricts
// unprivileged user namespaces (docs/development/linux-userns-sandbox.md). Two phases, by
// CYPHER_SANDBOX_EXPECT:
//
//   restricted  the real Landstrip fails here; the Runtime says exactly why and gives the scoped
//               command, which this test writes to CYPHER_SANDBOX_FIX_OUT for the job to run as is;
//   available   after that command: Landstrip sandboxes, the restriction is still on for every other
//               program, and a copy of Landstrip outside the profile's path is still refused.
//
// Landstrip comes from CYPHER_LANDSTRIP_MODULES (installed where a Runtime install keeps it,
// ~/.cypher/pi-runtime/versions/<version>/npm). Skipped anywhere CYPHER_SANDBOX_EXPECT is unset.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { copyFileSync, mkdtempSync, realpathSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { apparmorAttachment, FIX_LEAD, RECHECK, readHostFacts } from "./sandbox-host.ts";
import { doctor } from "./sandbox.ts";
import { unavailableLines } from "./core.ts";

const expect = process.env.CYPHER_SANDBOX_EXPECT;
const skip = expect ? false : "CYPHER_SANDBOX_EXPECT is not set (Linux CI only)";

function landstripBinary() {
  const modules = process.env.CYPHER_LANDSTRIP_MODULES;
  assert.ok(modules, "CYPHER_LANDSTRIP_MODULES must name the node_modules holding @landstrip/landstrip");
  const binary = createRequire(join(modules, "@landstrip", "landstrip", "package.json"))("@landstrip/landstrip").binaryPath();
  return realpathSync(binary);
}

test("restriction on: the sandbox is unavailable, the reason is AppArmor's, and the one command is scoped to Landstrip", { skip: skip || expect !== "restricted" }, () => {
  const facts = readHostFacts();
  assert.equal(facts.platform, "linux");
  assert.equal(facts.restrictUserns, "1", "the stock runner keeps kernel.apparmor_restrict_unprivileged_userns=1");
  const binary = landstripBinary();
  const status = doctor(binary);
  assert.equal(status.available, false, JSON.stringify(status));
  assert.match(status.error, /namespace/, "doctor's own failure text reaches the status (parameters.error)");
  assert.equal(status.problem.reason, "userns-apparmor", JSON.stringify(status.problem));
  const attachment = apparmorAttachment(binary);
  assert.match(attachment, /\/\.cypher\/pi-runtime\/versions\/\*\/npm\/node_modules\/@landstrip\/landstrip-linux-(x64|arm64)\/bin\/landstrip$/);
  assert.ok(status.problem.command.includes(`"${attachment}" flags=(unconfined) {' '  userns,'`), status.problem.command);
  assert.ok(!/sysctl/.test(status.problem.command));
  // What a chat shows (the in-chat notice and /perm): the reason, the lead, the command, the re-check.
  const lines = unavailableLines(status);
  for (const line of [status.problem.why, FIX_LEAD, `  ${status.problem.command}`, RECHECK]) assert.ok(lines.includes(line), line);
  console.log(["Permission control is unavailable on this device:", status.error, ...lines].join("\n"));
  if (process.env.CYPHER_SANDBOX_FIX_OUT) writeFileSync(process.env.CYPHER_SANDBOX_FIX_OUT, `${status.problem.command}\n`);
});

test("after the command: Landstrip sandboxes, the restriction stays on for everything else, the scope holds", { skip: skip || expect !== "available" }, () => {
  const facts = readHostFacts();
  assert.equal(facts.restrictUserns, "1", "the fix never turns the restriction off");
  const binary = landstripBinary();
  const status = doctor(binary);
  assert.equal(status.available, true, JSON.stringify(status));
  assert.equal(status.problem, undefined);
  // Any other program still can't map itself into a user namespace.
  const unshare = spawnSync("unshare", ["-Ur", "true"], { encoding: "utf8" });
  assert.notEqual(unshare.status, 0, `unshare -Ur should still be refused: ${unshare.stderr}`);
  // The same binary at a path the profile doesn't name is still refused.
  const elsewhere = join(mkdtempSync(join(tmpdir(), "landstrip-elsewhere-")), "landstrip");
  copyFileSync(binary, elsewhere);
  spawnSync("chmod", ["755", elsewhere]);
  const outside = doctor(elsewhere);
  assert.equal(outside.available, false, JSON.stringify(outside));
  assert.equal(outside.problem.reason, "userns-apparmor");
  // Inside the sandbox, a command can't make a user namespace of its own.
  const dir = mkdtempSync(join(tmpdir(), "landstrip-policy-"));
  const policy = join(dir, "policy.json");
  writeFileSync(policy, JSON.stringify({ filesystem: { allowRead: ["/"], denyRead: [], allowWrite: [dir], denyWrite: [] }, network: { allowNetwork: false, allowLocalBinding: false, allowAllUnixSockets: false, allowUnixSockets: [] } }));
  const run = spawnSync(binary, ["run", "-p", policy, "--", "/bin/sh", "-c", `unshare -Ur true && echo NESTED || echo nested-refused; touch ${join(dir, "ok")} && echo wrote`], { encoding: "utf8" });
  assert.match(run.stdout, /nested-refused/, run.stdout + run.stderr);
  assert.match(run.stdout, /wrote/, run.stdout + run.stderr);
});
