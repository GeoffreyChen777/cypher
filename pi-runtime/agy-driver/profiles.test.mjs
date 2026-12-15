// agy-fixes-3 (2026-12-11): an Antigravity chat's child runs on agy, held to its subagent profile's tools
// (policy-host.ts `agyProfileAllows`), at a thought level agy has; agy's own commands as one table
// (commands.ts) checked against Cypher's command table (protocol/vectors/commands-v1.json).
//
//   node --test pi-runtime/agy-driver/profiles.test.mjs
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { AGY_POLICY_TOOLS, agyProfileAllows, agyProfileTools, outsideProfileReason } from "./policy-host.ts";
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
    // Cypher's tools by their own names: bash as listed; no subagent (a child delegates no further), no goal tools.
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
    assert.equal(reason.includes("mcp_cypher_bash"), has("bash"));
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
  assert.deepEqual(AGY_SHARED_COMMANDS, ["compact", "goal"]);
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
