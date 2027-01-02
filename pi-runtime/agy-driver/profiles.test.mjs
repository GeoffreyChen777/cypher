// agy-fixes-3 (2026-12-11): an Antigravity chat's child runs on agy, held to its subagent profile's tools
// (policy-host.ts `agyProfileAllows`), at a thought level agy has; agy's own commands as one table
// (commands.ts) checked against Cypher's command table (protocol/vectors/commands-v1.json).
//
//   node --test pi-runtime/agy-driver/profiles.test.mjs
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { AGY_POLICY_TOOLS, AgyPolicy, agyProfileAllows, agyProfileTools, isDesktopStepMediaPath, outsideProfileReason } from "./policy-host.ts";
import { AGY_COMMAND_TABLE, AGY_COMMANDS, AGY_OFFERED_COMMANDS, AGY_SHARED_COMMANDS, commandsNote, refusedCommandText } from "./commands.ts";
import { thoughtLevel } from "./driver.ts";
import { bundledAgentsDir, discoverAgents } from "../tools/subagent.ts";

const here = dirname(fileURLToPath(import.meta.url));
const commands = JSON.parse(readFileSync(join(here, "..", "..", "protocol", "vectors", "commands-v1.json"), "utf8"));
/** agy's thought levels (1.5.25 `thought_level` config option, agy-acp-v1.json). */
const AGY_LEVELS = ["low", "medium", "high", "xhigh"];
const MESSAGING = ["send_message", "read_inbox", "reply_message"];
const FILE_TOOLS = ["read", "write", "edit", "ls", "grep", "find"];

/** A child's start config `tools` as the Rust harness builds it (crates/harness/src/pi/spawn.rs `child_tools`). */
function childTools(profile) {
  const tools = [...profile.tools];
  for (const tool of MESSAGING) if (!tools.includes(tool)) tools.push(tool);
  if (tools.some((tool) => FILE_TOOLS.includes(tool)) && !tools.includes("request_permission")) tools.push("request_permission");
  return tools;
}

const bundled = discoverAgents([bundledAgentsDir()]);

test("the bundled profiles are the ones these checks cover", () => {
  assert.deepEqual(bundled.map((agent) => agent.name).sort(), ["actor", "planner", "reviewer"]);
});

for (const profile of bundled) {
  test(`bundled profile ${profile.name}: on agy it gets exactly its tools`, () => {
    const only = childTools(profile);
    const has = (pi) => profile.tools.includes(pi);
    // agy's file tools follow the profile's read / write / edit; images are writes.
    assert.equal(agyProfileAllows("read_file", only), has("read"), "read_file");
    assert.equal(agyProfileAllows("view_file", only), has("read"), "view_file");
    assert.equal(agyProfileAllows("write_file", only), has("write"), "write_file");
    assert.equal(agyProfileAllows("edit_file", only), has("edit"), "edit_file");
    assert.equal(agyProfileAllows("generate_image", only), has("write"), "generate_image");
    // Cypher's tools by their own names (both plugin 1.0.3+ and legacy prefixes): bash as listed; no subagent, no goal tools.
    assert.equal(agyProfileAllows("mcp_cypher-antigravity_cypher_bash", only), has("bash"), "mcp_cypher-antigravity_cypher_bash");
    assert.equal(agyProfileAllows("mcp_cypher_bash", only), has("bash"), "mcp_cypher_bash");
    for (const tool of MESSAGING) assert.ok(agyProfileAllows(`mcp_cypher_${tool}`, only), tool);
    assert.ok(!agyProfileAllows("mcp_cypher_subagent", only), "subagent");
    assert.ok(!agyProfileAllows("mcp_cypher_goal_complete", only), "goal tools");
    // No owner MCP and no web unless listed; a tool the table does not know is outside every list.
    assert.ok(!agyProfileAllows("mcp_github_create_issue", only, ["github"]), "owner MCP");
    assert.ok(!agyProfileAllows("list_resources", only), "MCP resources");
    assert.ok(!agyProfileAllows("search_web", only), "web");
    assert.ok(!agyProfileAllows("some_future_tool", only), "unknown tool");
    // The question needs ask_user (a child has none); bookkeeping every run has.
    assert.ok(!agyProfileAllows("ask_question", only), "ask_question");
    for (const tool of ["update_steps", "update_focus", "finish"]) assert.ok(agyProfileAllows(tool, only), tool);
    // Cypher's turned-off tools keep their own pointer (the deny row decides).
    assert.equal(AGY_POLICY_TOOLS.run_command.as, "deny");
    // Read-only profiles never get a write tool.
    if (profile.readOnly) for (const tool of ["write_file", "edit_file", "generate_image"]) assert.ok(!agyProfileAllows(tool, only), `${profile.name} is read-only: ${tool}`);
    // The reason lists what the run has, in agy's names.
    const reason = outsideProfileReason("write_file", agyProfileTools(only, ["bash", ...MESSAGING, "request_permission", "goal_complete"]), profile.name);
    assert.match(reason, new RegExp(`the ${profile.name} subagent's profile limits it to`));
    assert.equal(reason.includes("mcp_cypher-antigravity_cypher_bash"), has("bash"));
    assert.ok(!reason.includes("goal_complete"), reason);
  });

  test(`bundled profile ${profile.name}: thinking ${profile.thinking ?? "(none)"} is a level agy has`, () => {
    if (!profile.thinking) return;
    assert.ok(AGY_LEVELS.includes(thoughtLevel(profile.thinking)), `${profile.thinking} → ${thoughtLevel(profile.thinking)}`);
  });
}

test("actor's thinking max is agy's xhigh (the harness's agy_level and the driver's table agree)", () => {
  assert.equal(thoughtLevel("max"), "xhigh");
  assert.equal(thoughtLevel("xhigh"), "xhigh");
});

test("agy's commands: one table; Cypher passes through exactly the class-2 runtime commands on agy (commands-v1.json `agy:*`)", () => {
  const runOnAgy = commands.table
    .filter((row) => row.kind === "runtime" && String(row.runtimes?.agy?.run ?? "").startsWith("agy:"))
    .map((row) => row.name);
  assert.deepEqual(AGY_OFFERED_COMMANDS, runOnAgy);
  // `shared`: Cypher's table has the name (the user has `/<name>` in Cypher).
  const cypherNames = new Set(commands.table.map((row) => row.name));
  for (const name of AGY_COMMANDS) assert.equal(AGY_COMMAND_TABLE[name].shared, cypherNames.has(name), name);
  assert.deepEqual(AGY_SHARED_COMMANDS, ["compact", "usage", "goal"]);
});

test("agy's commands Cypher does not run are refused with what Cypher has, and named in the prompt line so the model never suggests them", () => {
  const note = commandsNote();
  for (const name of AGY_COMMANDS) {
    const row = AGY_COMMAND_TABLE[name];
    if (row.offered || row.shared) assert.ok(!note.includes(`/${name},`) && !note.includes(`/${name} `), `${name} is a Cypher command: ${note}`);
    else assert.ok(note.includes(`/${name}`), `${name} in ${note}`);
  }
  for (const name of ["schedule", "browser", "swarm", "run-workflow"]) assert.match(note, new RegExp(`/${name}\\b`));
  assert.match(refusedCommandText("schedule"), /routine/);
  assert.ok(!/goal/.test(refusedCommandText("schedule")));
  // A command agy announces later, with no row, is hidden too.
  assert.match(commandsNote([...AGY_COMMANDS, "teleport"]), /\/teleport/);
});

test("DesktopSubRunner agy self-media read_file allowlist: allows own steps media and blocks all escapes", async () => {
  const root = mkdtempSync(join(tmpdir(), "cypher-agy-desktop-media-"));
  try {
    const brainRoot = join(root, "brain");
    const artifactDir = join(brainRoot, "conv-own");
    const siblingDir = join(brainRoot, "conv-sibling");
    const workspaceDir = join(root, "workspace");
    const step4Dir = join(artifactDir, ".system_generated", "steps", "4");
    const siblingStepDir = join(siblingDir, ".system_generated", "steps", "1");
    mkdirSync(step4Dir, { recursive: true });
    mkdirSync(siblingStepDir, { recursive: true });
    mkdirSync(workspaceDir, { recursive: true });

    const mediaJpg = join(step4Dir, "media_0.jpg");
    const outputTxt = join(step4Dir, "output.txt");
    const siblingMedia = join(siblingStepDir, "media_0.jpg");
    const workspaceSecret = join(workspaceDir, ".env");
    const brainNote = join(artifactDir, "notes.md");
    writeFileSync(mediaJpg, "fake-jpg");
    writeFileSync(outputTxt, "truncated tool output");
    writeFileSync(siblingMedia, "other-conv");
    writeFileSync(workspaceSecret, "SECRET=1");
    writeFileSync(brainNote, "outside steps");

    // Symlink inside steps pointing outside, plus dangling symlink pointing outside.
    const escapingLink = join(step4Dir, "escape.txt");
    symlinkSync(workspaceSecret, escapingLink);
    const danglingLink = join(step4Dir, "dangling.txt");
    symlinkSync(join(workspaceDir, "nonexistent-secret"), danglingLink);

    let ownerAsked = 0;
    const desktopOnly = ["desktop_windows", "desktop_inspect_ui", "desktop_screenshot", "desktop_act"];
    const makePolicy = (only = desktopOnly, dir = () => artifactDir) =>
      new AgyPolicy({
        cwd: workspaceDir,
        permissions: () => {
          throw new Error("should not reach Permissions for desktop step media allowlist or profile deny");
        },
        ask: async () => {
          ownerAsked += 1;
          return undefined;
        },
        branch: () => [],
        only,
        cypherTools: () => desktopOnly,
        artifactDir: dir,
      });

    const policy = makePolicy();
    const host = { toolCallId: "tc-1" };

    // 1. Allowed: read_file & view_file strictly inside <artifactDir>/.system_generated/steps/.
    assert.deepEqual(await policy.decide("read_file", { Path: mediaJpg }, host), { ok: true });
    assert.deepEqual(await policy.decide("read_file", { AbsolutePath: outputTxt }, host), { ok: true });
    assert.deepEqual(await policy.decide("view_file", { AbsolutePath: mediaJpg }, host), { ok: true });
    // Hook path also auto-approves without asking the owner.
    assert.deepEqual(await policy.hook("tc-hook-1", "read_file", { Path: mediaJpg }), { decision: "auto_approve" });
    assert.equal(ownerAsked, 0, "self-generated step media must never trigger an owner approval card");

    // 2. Denied: `..` traversal out of steps/ (even if normalized inside or outside).
    const traversalOut = `${step4Dir}/../../../../workspace/.env`;
    const traversalSibling = `${step4Dir}/../../../conv-sibling/.system_generated/steps/1/media_0.jpg`;
    const traversalBounce = `${step4Dir}/../4/media_0.jpg`;
    for (const badPath of [traversalOut, traversalSibling, traversalBounce]) {
      const res = await policy.decide("read_file", { Path: badPath }, host);
      assert.equal(res.ok, false, `traversal must be denied: ${badPath}`);
      assert.match(res.reason, /limits it to/);
    }

    // 3. Denied: symlink escaping outside .system_generated/steps and dangling symlink.
    for (const linkPath of [escapingLink, danglingLink]) {
      const res = await policy.decide("read_file", { Path: linkPath }, host);
      assert.equal(res.ok, false, `symlink escape must be denied: ${linkPath}`);
      assert.match(res.reason, /limits it to/);
    }

    // 4. Denied: workspace file, sibling conversation brain dir, artifactDir outside steps, steps dir itself, relative path.
    for (const badPath of [
      workspaceSecret,
      siblingMedia,
      brainNote,
      join(artifactDir, ".system_generated", "steps"),
      ".system_generated/steps/4/media_0.jpg",
      "",
    ]) {
      const res = await policy.decide("read_file", { Path: badPath }, host);
      assert.equal(res.ok, false, `path outside own steps must be denied: ${badPath}`);
      assert.match(res.reason, /limits it to/);
    }

    // 5. Denied: write_file / edit_file even inside .system_generated/steps/.
    for (const writeTool of ["write_file", "edit_file"]) {
      const res = await policy.decide(writeTool, { Path: outputTxt, Content: "x" }, host);
      assert.equal(res.ok, false, `${writeTool} must remain denied inside steps`);
      assert.match(res.reason, /limits it to/);
    }

    // 6. Denied: non-desktop restricted profile (no desktop_* tool in `only`) or missing artifactDir.
    const nonDesktopPolicy = makePolicy(["bash"]);
    const nonDesktopRes = await nonDesktopPolicy.decide("read_file", { Path: mediaJpg }, host);
    assert.equal(nonDesktopRes.ok, false);
    assert.match(nonDesktopRes.reason, /limits it to/);

    const noArtifactPolicy = makePolicy(desktopOnly, () => undefined);
    const noArtifactRes = await noArtifactPolicy.decide("read_file", { Path: mediaJpg }, host);
    assert.equal(noArtifactRes.ok, false);
    assert.match(noArtifactRes.reason, /limits it to/);

    // 7. Denied: if .system_generated/steps itself is a symlink escaping artifactDir.
    const symlinkedBrain = join(brainRoot, "conv-symlink-steps");
    mkdirSync(join(symlinkedBrain, ".system_generated"), { recursive: true });
    symlinkSync(workspaceDir, join(symlinkedBrain, ".system_generated", "steps"));
    assert.equal(isDesktopStepMediaPath(join(symlinkedBrain, ".system_generated", "steps", ".env"), symlinkedBrain), false);

    assert.equal(ownerAsked, 0);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
