// The shared tool module (docs/design/runtimes.md §6.1) changed where Cypher's
// tools are defined, not what Pi receives: every `registerTool` definition of
// the permission extension, the bot tools and the memory tools is compared
// with the snapshot taken from the tree before the move (4e75fcf9,
// fixtures/pi-registrations-4e75fcf9.json): names, labels, descriptions, the
// parameters' JSON, prompt snippets and guidelines, Pi's renderers (by
// source hash) and every other field, plus the extensions' commands and event
// handlers. Loaded through the staged Pi's own extension loader.
//
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test <this file>
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

import { snapshot } from "./pi-registrations.mjs";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");
const here = dirname(fileURLToPath(import.meta.url));
const piRuntime = join(here, "..");
const harnessPi = join(here, "..", "..", "crates", "harness", "src", "pi");
const before = JSON.parse(readFileSync(join(here, "fixtures", "pi-registrations-4e75fcf9.json"), "utf8"));

/**
 * Fields added on purpose since the snapshot, by `<extension> <tool>`: each is checked, then
 * taken out so the rest still compares byte for byte with the snapshot.
 */
const ADDED_SINCE = {
  // A plan step's session started as a goal (docs/design/commands.md §3.2, §9.5).
  "bot-tools start_session": { property: "goal", schema: { type: "boolean" } },
};

/**
 * Tools added on purpose since the snapshot, by `<extension> <tool>`: each is checked (its label
 * and its parameters), then left out so the rest still compares with the snapshot in order.
 */
const TOOLS_ADDED_SINCE = {
  // A workspace chat in topics (docs/design/workspace-segments.md §6, §7.4); the labels are the
  // chips' (cypher_proto::view::bot_chip_content).
  "bot-tools record_decision": { label: "Decision recorded", parameters: ["decision", "quote", "supersedes"] },
  "bot-tools list_decisions": { label: "Checked decisions", parameters: ["query", "includeInactive"] },
  "bot-tools finish_topic": { label: "Summarized topic", parameters: ["title", "summary"] },
};

/**
 * Fields the permission extension's checked copies take from Pi's own built-in tools, which Pi has
 * changed since the snapshot (Pi 1.5.2 → 1.10.0: find's and grep's glob wording with 1.6.0's
 * relative find patterns, bash's `full_output_error` with 1.6.1). By `<extension> <tool>`: the
 * built-in (`create<Name>ToolDefinition` of the staged Pi) and the paths taken from it. Each must
 * equal the staged Pi's own value; it is then put back to the snapshot's so the rest still
 * compares byte for byte.
 */
const FROM_PI_SINCE = {
  "cypher-permissions find": { factory: "createFindToolDefinition", paths: ["parameters.properties.pattern.description"] },
  "cypher-permissions grep": { factory: "createGrepToolDefinition", paths: ["parameters.properties.glob.description"] },
  "cypher-permissions bash": { factory: "createBashToolDefinition", paths: ["outputSchema.properties.full_output_error"] },
};

const at = (object, path) => path.split(".").reduce((value, key) => value?.[key], object);
function setAt(object, path, value) {
  const keys = path.split(".");
  const parent = keys.slice(0, -1).reduce((node, key) => node[key], object);
  if (value === undefined) delete parent[keys.at(-1)];
  else parent[keys.at(-1)] = value;
}

async function asBeforePiChanged(extension, tool, snapshotTool) {
  const from = FROM_PI_SINCE[`${extension} ${tool.name}`];
  if (!from) return tool;
  const pi = await import(pathToFileURL(join(stage, "pi", "dist", "index.js")).href);
  const builtin = pi[from.factory](process.cwd());
  const copy = structuredClone(tool);
  const parameters = JSON.parse(copy["parameters#json"]);
  for (const path of from.paths) {
    assert.deepEqual(at(copy, path), at(builtin, path), `${extension} ${tool.name}: ${path} is the staged Pi's own`);
    assert.ok(at(copy, path) !== undefined, `${extension} ${tool.name}: ${path} is there`);
    setAt(copy, path, structuredClone(at(snapshotTool, path)));
    if (path.startsWith("parameters.")) setAt(parameters, path.slice("parameters.".length), at(snapshotTool, path));
  }
  copy["parameters#json"] = JSON.stringify(parameters);
  return copy;
}

function notAddedSince(extension, tools) {
  return tools.filter((tool) => {
    const added = TOOLS_ADDED_SINCE[`${extension} ${tool.name}`];
    if (!added) return true;
    assert.equal(tool.label, added.label, `${extension} ${tool.name}: label`);
    assert.deepEqual(Object.keys(JSON.parse(tool["parameters#json"]).properties), added.parameters, `${extension} ${tool.name}: parameters`);
    return false;
  });
}

function withoutAdded(extension, tool) {
  const added = ADDED_SINCE[`${extension} ${tool.name}`];
  if (!added) return tool;
  const parameters = JSON.parse(tool["parameters#json"]);
  const field = parameters.properties[added.property];
  assert.ok(field, `${extension} ${tool.name}: ${added.property} is there`);
  for (const [key, value] of Object.entries(added.schema)) assert.equal(field[key], value, `${extension} ${tool.name}: ${added.property}.${key}`);
  delete parameters.properties[added.property];
  const { [added.property]: _parsed, ...properties } = tool.parameters.properties;
  return { ...tool, parameters: { ...tool.parameters, properties }, "parameters#json": JSON.stringify(parameters) };
}

test("registrations: what Pi receives is byte-identical to before the shared tool module", async () => {
  const now = await snapshot(stage, piRuntime, harnessPi);
  const added = new Set();
  for (const extension of Object.keys(now)) {
    for (const tool of now[extension].tools) if (TOOLS_ADDED_SINCE[`${extension} ${tool.name}`]) added.add(`${extension} ${tool.name}`);
    const snapshotTools = new Map((before[extension]?.tools ?? []).map((tool) => [tool.name, tool]));
    now[extension].tools = await Promise.all(
      notAddedSince(extension, now[extension].tools)
        .map((tool) => withoutAdded(extension, tool))
        .map((tool) => asBeforePiChanged(extension, tool, snapshotTools.get(tool.name))),
    );
  }
  assert.deepEqual([...added].sort(), Object.keys(TOOLS_ADDED_SINCE).sort(), "every tool added since is registered");
  assert.deepEqual(Object.keys(now), Object.keys(before));
  for (const extension of Object.keys(before)) {
    assert.deepEqual(now[extension].tools.map((tool) => tool.name), before[extension].tools.map((tool) => tool.name), `${extension}: the same tools, in the same order`);
    for (const [index, tool] of before[extension].tools.entries()) {
      assert.deepEqual(now[extension].tools[index], tool, `${extension} ${tool.name}`);
      assert.equal(now[extension].tools[index]["parameters#json"], tool["parameters#json"], `${extension} ${tool.name}: the schema's bytes`);
    }
    assert.deepEqual(now[extension].commands, before[extension].commands, `${extension}: commands`);
    assert.deepEqual(now[extension].handlers, before[extension].handlers, `${extension}: event handlers`);
  }
});

test("registrations: ask_user through Pi's loader is pi-ask-user 0.17.2's registration (commands.md §4)", async () => {
  // fixtures/pi-ask-user-0.17.2.json was recorded from the package itself (ask-user-fixture.mjs)
  // before step 4 dropped it; the extension that replaces it must register the same tool.
  const fixture = JSON.parse(readFileSync(join(here, "fixtures", "pi-ask-user-0.17.2.json"), "utf8"));
  const loader = await import(pathToFileURL(join(stage, "pi", "dist", "core", "extensions", "loader.js")).href);
  const loaded = await loader.loadExtensions([join(piRuntime, "extensions", "cypher-ask-user.ts")], here);
  assert.deepEqual(loaded.errors, []);
  const [extension] = loaded.extensions;
  assert.deepEqual([...extension.tools.keys()], ["ask_user"]);
  const registered = extension.tools.get("ask_user").definition;
  for (const key of Object.keys(fixture.registration)) {
    if (key === "parameters#json") continue;
    assert.deepEqual(registered[key], fixture.registration[key], key);
  }
  assert.equal(JSON.stringify(registered.parameters), fixture.registration["parameters#json"], "the schema's bytes");
  assert.deepEqual([...extension.commands.keys()], [], "no commands, as pi-ask-user");
  assert.deepEqual([...extension.handlers.keys()], ["resources_discover"], "the skill's path");
  // The staged Runtime carries the skill the package shipped.
  const skill = join(stage, "skills", "ask-user", "SKILL.md");
  assert.match(readFileSync(skill, "utf8"), /^---\nname: ask-user\n/);
  assert.ok(!existsSync(join(stage, "npm", "node_modules", "pi-ask-user")), "pi-ask-user is not bundled");
});
