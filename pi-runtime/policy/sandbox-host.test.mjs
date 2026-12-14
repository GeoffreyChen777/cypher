// Why a host can't sandbox, and the fix command: the shared vector, the doctor wiring, and the
// text a chat shows (docs/development/linux-userns-sandbox.md).
import { test } from "node:test";
import assert from "node:assert/strict";
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { apparmorAttachment, apparmorProfileName, sandboxProblem, FIX_LEAD, FIX_LEAD_SYSTEM, RECHECK } from "./sandbox-host.ts";
import { doctor } from "./sandbox.ts";
import { unavailableLines } from "./core.ts";

const vectors = JSON.parse(readFileSync(new URL("../../protocol/vectors/sandbox-host-v1.json", import.meta.url), "utf8"));
// The ubuntu-24.04 runner's doctor reply, verbatim (run 49301365069), NUL included.
const RUNNER_REPLY =
  '{"parameters":{"available":{"filesystemTiers":[],"networkMediation":false,"processIsolation":false,"unixSocketFiltering":false},"backend":"container","error":"cannot set up sandbox: namespace probe: deny namespace setgroups: Permission denied (os error 13)","ok":false,"platform":"linux","supported":{"filesystemTiers":["allowWrite","denyWrite","allowRead","denyRead","denyReadAlways","denyWriteAlways"],"networkMediation":true,"processIsolation":true,"unixSocketFiltering":true}}}\0';

test("sandbox-host-v1: every case's problem, as the engine sends it", () => {
  assert.ok(vectors.cases.length >= 12);
  for (const item of vectors.cases) {
    assert.deepEqual(sandboxProblem(item.error, { platform: item.platform, ...item.facts }, item.binary ?? undefined), item.problem, item.name);
  }
  // Every reason the table has is covered, with and without a command.
  const reasons = new Set(vectors.cases.map((item) => item.problem.reason));
  for (const reason of ["userns-apparmor", "userns-disabled", "userns-blocked", "landlock", "other"]) assert.ok(reasons.has(reason), reason);
  assert.ok(vectors.cases.some((item) => item.problem.command) && vectors.cases.some((item) => item.problem.reason === "userns-apparmor" && !item.problem.command));
  // Only userns-disabled has the system-wide switch, and every such case does.
  for (const item of vectors.cases) assert.equal(Boolean(item.problem.systemCommand), item.problem.reason === "userns-disabled", item.name);
});

test("sandbox-host-v1: attachments and profile names", () => {
  for (const item of vectors.attachments) assert.equal(apparmorAttachment(item.binary) ?? null, item.attachment, item.binary);
  for (const item of vectors.names) assert.equal(apparmorProfileName(item.attachment), item.name, item.attachment);
});

test("the fix command: one line, the profile Ubuntu documents, scoped to the attachment, loaded at once", () => {
  const item = vectors.cases.find((entry) => entry.problem.command);
  const command = item.problem.command;
  assert.ok(!command.includes("\n"), "one line");
  assert.ok(!/sysctl/.test(command), "never the global switch");
  const attachment = apparmorAttachment(item.binary);
  const name = apparmorProfileName(attachment);
  assert.ok(command.includes(`'profile ${name} "${attachment}" flags=(unconfined) {' '  userns,' '}'`), command);
  assert.ok(command.startsWith("printf '%s\\n' 'abi <abi/4.0>,' 'include <tunables/global>' "), command);
  assert.ok(command.endsWith(`| sudo tee /etc/apparmor.d/${name} >/dev/null && sudo apparmor_parser -r /etc/apparmor.d/${name}`), command);
});

test("doctor: the runner's failure becomes a problem with the command for the binary that failed", () => {
  const dir = mkdtempSync(join(tmpdir(), "sandbox-host-"));
  try {
    const binary = join(dir, "landstrip");
    writeFileSync(join(dir, "reply"), RUNNER_REPLY);
    writeFileSync(binary, `#!/bin/sh\ncat '${join(dir, "reply")}'\nexit 1\n`);
    chmodSync(binary, 0o755);
    const status = doctor(binary, () => ({ platform: "linux", restrictUserns: "1" }));
    assert.equal(status.available, false);
    assert.equal(status.error, "cannot set up sandbox: namespace probe: deny namespace setgroups: Permission denied (os error 13)");
    assert.deepEqual(status.problem, sandboxProblem(status.error, { platform: "linux", restrictUserns: "1" }, binary));
    assert.equal(status.problem.reason, "userns-apparmor");
    // A temp dir may hold characters the profile can't name; when it can, the command names this binary.
    if (status.problem.command) assert.ok(status.problem.command.includes(`"${binary}"`), status.problem.command);
    // The same failure where no fact explains it: no command.
    const blocked = doctor(binary, () => ({ platform: "linux" }));
    assert.equal(blocked.problem.reason, "userns-blocked");
    assert.equal(blocked.problem.command, undefined);
    // A working doctor carries no problem.
    writeFileSync(join(dir, "reply"), '{"parameters":{"ok":true,"platform":"linux"}}\0');
    writeFileSync(binary, `#!/bin/sh\ncat '${join(dir, "reply")}'\n`);
    assert.deepEqual(doctor(binary, () => ({ platform: "linux", restrictUserns: "1" })), { available: true, binary, implementation: "landlock" });
    // No binary: a problem too, without a command.
    const missing = doctor(join(dir, "nope"), () => ({ platform: "linux", restrictUserns: "1" }));
    assert.equal(missing.problem.reason, "other");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("a chat's notice and /perm: the reason, the command on its own line, how to re-check", () => {
  const item = vectors.cases[0];
  const lines = unavailableLines({ available: false, error: item.error, problem: item.problem });
  assert.ok(lines.includes(item.problem.why));
  assert.ok(lines.includes(vectors.display.fixLead) && FIX_LEAD === vectors.display.fixLead);
  assert.ok(lines.includes(`  ${item.problem.command}`));
  assert.equal(lines.at(-1), RECHECK);
  // Turned off for the whole system: the sysctl, under the lead that says it is system-wide.
  const system = vectors.cases.find((entry) => entry.problem.reason === "userns-disabled");
  assert.ok(FIX_LEAD_SYSTEM === vectors.display.fixLeadSystem);
  assert.deepEqual(unavailableLines({ available: false, error: system.error, problem: system.problem }), [
    "",
    system.problem.why,
    FIX_LEAD_SYSTEM,
    "",
    `  ${system.problem.systemCommand}`,
    "",
    RECHECK,
  ]);
  const noFix = vectors.cases.find((entry) => entry.problem.reason === "userns-blocked");
  assert.deepEqual(unavailableLines({ available: false, error: noFix.error, problem: noFix.problem }), ["", noFix.problem.why]);
  assert.deepEqual(unavailableLines({ available: false, error: "x" }), []);
});
