// The staged half of features/claude-one-off.test.mjs (docs/design/runtimes.md §15.14): in a
// Pi process of the staged Runtime (PI_PACKAGE_DIR = <stage>/pi, nothing else set), a
// Claude-subscription helper model finds the bundle's Agent SDK and loads its query(), both
// as Node loads the module and as Pi's extension loader (jiti, `moduleCache: false`) does.
// Nothing is sent: the query is never called.
//
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test <this file>
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { join } from "node:path";
import { test } from "node:test";
import { pathToFileURL } from "node:url";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");
// As a Pi child sees it: the package dir only.
delete process.env.CYPHER_PI_RUNTIME_STAGE;
process.env.PI_PACKAGE_DIR = join(stage, "pi");
const sdkEntry = join(stage, "npm", "node_modules", "@anthropic-ai", "claude-agent-sdk", "sdk.mjs");

test("the bundle's Agent SDK is found beside Pi and its query() loads", async () => {
  const { agentSdkEntry, loadAgentSdkQuery } = await import("./claude-one-off.ts");
  const { realpathSync } = await import("node:fs");
  assert.equal(realpathSync(agentSdkEntry()), realpathSync(sdkEntry));
  assert.equal(typeof (await loadAgentSdkQuery()), "function");
});

test("as Pi's extension loader loads the module", async () => {
  const piRequire = createRequire(join(stage, "npm", "node_modules", "@earendil-works", "pi-coding-agent", "package.json"));
  const { createJiti } = await import(pathToFileURL(piRequire.resolve("jiti")).href);
  const jiti = createJiti(import.meta.url, { moduleCache: false });
  const module = await jiti.import(new URL("./claude-one-off.ts", import.meta.url).pathname);
  assert.equal(typeof (await module.loadAgentSdkQuery()), "function");
  const models = module.piHelperModels(() => undefined);
  assert.equal(models.find("claude-bridge", "claude-haiku-5-5").api, module.SDK_API);
});
