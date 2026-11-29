// Custom commands' argument rules are Pi's prompt templates exactly (docs/design/commands.md
// §5.2): protocol/vectors/command-templates-v1.json, which the engine runs against its port
// (crates/proto/src/command_templates.rs), run here against the staged Pi's own
// `parseCommandArgs` and `substituteArgs`, so the two never differ.
//
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test <this file>
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");
const here = dirname(fileURLToPath(import.meta.url));
const vector = JSON.parse(readFileSync(join(here, "..", "..", "protocol", "vectors", "command-templates-v1.json"), "utf8"));
const { parseCommandArgs, substituteArgs } = await import(pathToFileURL(join(stage, "pi", "dist", "core", "prompt-templates.js")).href);

test("the vector is Pi's parseCommandArgs", () => {
  assert.equal(vector.version, 1);
  for (const { input, expect } of vector.parse) assert.deepEqual(parseCommandArgs(input), expect, JSON.stringify(input));
});

test("the vector is Pi's substituteArgs", () => {
  for (const { template, args, expect } of vector.substitute) assert.equal(substituteArgs(template, args), expect, JSON.stringify(template));
  for (const { body, args, expect } of vector.expand) assert.equal(substituteArgs(body, parseCommandArgs(args)), expect, JSON.stringify(body));
});
