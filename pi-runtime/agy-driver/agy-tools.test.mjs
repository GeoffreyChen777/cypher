// The tool split (docs/development/agy-tool-split.md): every tool agy offers has a row in Cypher's table.
// The fixture (fixtures/agy-<version>-tools.json) is agy's own tool list as recorded for that version; when a
// new agy adds a tool, re-record the fixture (its `rerecord` note) and this test names each tool that has no
// row in AGY_POLICY_TOOLS (pi-runtime/agy-driver/policy-host.ts), so none is left to ask the owner unplanned.
//
//   node --test pi-runtime/agy-driver/agy-tools.test.mjs
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { AGY_POLICY_TOOLS, AGY_POINTERS } from "./policy-host.ts";
import { TESTED_AGY } from "./driver.ts";

const here = dirname(fileURLToPath(import.meta.url));
const fixtures = readdirSync(join(here, "fixtures")).filter((name) => /^agy-[\d.]+-tools\.json$/.test(name));
const acp = JSON.parse(readFileSync(join(here, "..", "..", "protocol", "vectors", "agy-acp-v1.json"), "utf8"));

/** Every tool name a fixture says agy offers or accepts (MCP tools of a server are the table's `mcp_` rule, not rows). */
function offered(fixture) {
  const names = new Set([
    ...Object.keys(fixture.defaultAgent ?? {}),
    ...Object.keys(fixture.whitelistAgent?.got ?? {}),
    ...Object.keys(fixture.addedWhenClientHasMcpServers ?? {}),
    ...(fixture.registry?.accepted ?? []),
    ...(fixture.registry?.deprecatedNoEffect ?? []),
    ...Object.keys(fixture.registry?.aliases ?? {}),
  ]);
  return [...names].filter((name) => !name.startsWith("mcp_<"));
}

test("every tested agy version has a recorded tool fixture", () => {
  for (const version of TESTED_AGY) assert.ok(fixtures.includes(`agy-${version}-tools.json`), `fixtures/agy-${version}-tools.json`);
});

for (const file of fixtures) {
  test(`${file}: every tool agy offers has a row in AGY_POLICY_TOOLS (unclassified tools fail here)`, () => {
    const fixture = JSON.parse(readFileSync(join(here, "fixtures", file), "utf8"));
    const missing = offered(fixture).filter((name) => !AGY_POLICY_TOOLS[name]);
    assert.deepEqual(missing, [], `agy ${fixture.agy} offers tools Cypher has no rule for: ${missing.join(", ")}. Classify each in policy-host.ts (agy's own → decided as Pi's twin or allowed; Cypher has one → deny with a pointer).`);
    assert.ok(typeof fixture.rerecord === "string" && fixture.rerecord.length > 0, "the fixture says how to re-record it");
  });
}

test("the table's turned-off tools name the Cypher tool to use instead", () => {
  for (const [name, row] of Object.entries(AGY_POLICY_TOOLS)) if (row.as === "deny") assert.ok(Object.values(AGY_POINTERS).includes(row.reason), `${name}: its reason is one of AGY_POINTERS`);
  assert.equal(AGY_POLICY_TOOLS.run_command.as, "deny");
  assert.match(AGY_POLICY_TOOLS.run_command.reason, /mcp_cypher-antigravity_cypher_bash/);
  assert.equal(AGY_POLICY_TOOLS.wait.as, "deny");
  assert.match(AGY_POLICY_TOOLS.wait.reason, /mcp_cypher-antigravity_cypher_wait/);
});

/** A table row as the vector's `policy` column words it. */
function policyWord(tool) {
  const row = AGY_POLICY_TOOLS[tool];
  if (!row) return tool.startsWith("mcp_") ? "other" : "ask";
  if (row.as === "files") return row.capability;
  return row.as;
}

test("agy-acp-v1.json toolKinds: each row's `policy` is the table's decision for that tool", () => {
  for (const item of acp.toolKinds) assert.equal(item.policy, policyWord(item.tool), item.tool);
});
