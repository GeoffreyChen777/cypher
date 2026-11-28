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
import { readFileSync } from "node:fs";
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
  for (const extension of Object.keys(now)) now[extension].tools = now[extension].tools.map((tool) => withoutAdded(extension, tool));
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

test("registrations: the ask_user descriptor is pi-ask-user's own definition", async () => {
  const loader = await import(pathToFileURL(join(stage, "pi", "dist", "core", "extensions", "loader.js")).href);
  const loaded = await loader.loadExtensions([join(stage, "npm", "node_modules", "pi-ask-user", "index.ts")], here);
  assert.deepEqual(loaded.errors, []);
  const registered = loaded.extensions[0].tools.get("ask_user").definition;
  const { askUserTool } = await import(pathToFileURL(join(here, "ask-user.ts")).href);
  const { modelFacing } = await import(pathToFileURL(join(here, "tool.ts")).href);
  const descriptor = askUserTool(registered);
  const facing = modelFacing(descriptor);
  for (const key of ["name", "label", "description", "promptSnippet", "promptGuidelines", "exposure"]) assert.deepEqual(facing[key], registered[key], key);
  assert.equal(JSON.stringify(facing.parameters), JSON.stringify(registered.parameters));
  assert.equal(descriptor.exposure, "model-only");
});
