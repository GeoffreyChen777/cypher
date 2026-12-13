// The Artifacts tools against the Claude Agent SDK the staged Runtime bundles
// (docs/development/claude-sdk-artifacts.md): the recording in fixtures/claude-artifacts-tools.json
// must be of the bundled SDK and CLI, and the SDK must still offer the built-ins the driver asks for.
// The rest of the table's checks need no install and are artifacts.test.mjs.
//
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test <this file>
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { ARTIFACTS_SWITCH } from "../policy/claude-artifacts.ts";
import { BUILTIN_TOOLS } from "./driver.ts";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");
const here = dirname(fileURLToPath(import.meta.url));
const recorded = JSON.parse(readFileSync(join(here, "fixtures", "claude-artifacts-tools.json"), "utf8"));
// The bundle's own install, not whatever pi-runtime/node_modules a developer happens to have.
const require = createRequire(join(stage, "npm", "package.json"));

test("the recorded CLI is the bundled one (another SDK: re-record signed in, classify its tools)", () => {
  const sdkDir = dirname(require.resolve("@anthropic-ai/claude-agent-sdk"));
  const pkg = JSON.parse(readFileSync(join(sdkDir, "package.json"), "utf8"));
  const cli = String(pkg.claudeCodeVersion ?? JSON.parse(readFileSync(join(sdkDir, "manifest.json"), "utf8")).version);
  assert.deepEqual(
    { sdk: pkg.version, cli },
    { sdk: recorded.sdk, cli: recorded.cli },
    "the Artifacts tools were recorded on another Claude Code: run `node pi-runtime/claude-driver/fixtures/record-artifacts.mjs` signed in, then give every new tool a row in policy/claude-artifacts.ts",
  );
});

test("the SDK still has the built-ins the driver asks for, Artifact (the server's switch) among them", async () => {
  const sdk = await import(require.resolve("@anthropic-ai/claude-agent-sdk"));
  const known = new Set(sdk.BUILTIN_TOOL_NAMES);
  for (const name of BUILTIN_TOOLS) assert.ok(known.has(name), name);
  assert.ok(BUILTIN_TOOLS.includes(ARTIFACTS_SWITCH));
});
