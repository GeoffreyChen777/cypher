// Web search after phase 4b (docs/design/runtimes.md §15.14). A Pi chat searches with Pi's own
// pi-web-search, unpatched: its conversation model's native search, as it always did; the
// Claude web-search fallback (pi-web-search-claude-bridge, and the two patches that let it pin
// a `claude-bridge/*` model) only ever acted while the conversation model was a
// pi-claude-bridge one, and went with the bridge. A Claude chat runs on the Claude runtime and
// searches with Claude Code's own WebSearch (claude-driver/driver.test.mjs, BUILTIN_TOOLS).
// No network: no search is sent.
//
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test <this file>
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";
import { pathToFileURL } from "node:url";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");
const modules = join(stage, "npm", "node_modules");
const search = join(modules, "pi-web-search", "src");

// No web-search.json, no PI_WEB_SEARCH_CONFIG: what a Cypher agent dir has.
const scratch = realpathSync(mkdtempSync(join(tmpdir(), "pi-web-search-")));
const agentDir = join(scratch, "agent");
mkdirSync(agentDir, { recursive: true });
process.env.PI_CODING_AGENT_DIR = agentDir;
delete process.env.PI_WEB_SEARCH_CONFIG;
after(() => rmSync(scratch, { recursive: true, force: true }));

const piRequire = createRequire(join(modules, "@earendil-works/pi-coding-agent", "package.json"));
const { createJiti } = await import(pathToFileURL(piRequire.resolve("jiti")).href);
const jiti = createJiti(import.meta.url);
const { webSearch } = await jiti.import(join(search, "web_search.ts"));
const { getWebSearchModel } = await jiti.import(join(search, "utils.ts"));

const GPT = { id: "gpt-5.5", provider: "openai-codex", api: "openai-codex-responses", name: "GPT-5.5" };
const GATEWAY = { id: "qwen-max", provider: "gateway", api: "openai-completions", name: "Qwen Max" };
const CLAUDE = { id: "claude-haiku-5-5", provider: "claude-bridge", api: "claude-bridge", name: "Claude Haiku 5.5" };
const registry = {
  find: (provider, id) => [GPT, GATEWAY, CLAUDE].find((model) => model.provider === provider && model.id === id),
  getAvailable: () => [GPT, GATEWAY],
};
const context = (model) => ({ model, modelRegistry: registry });

test("the bundle has pi-web-search as published and no Claude web-search fallback", () => {
  for (const gone of ["pi-claude-bridge", "pi-web-search-claude-bridge"]) {
    assert.ok(!existsSync(join(modules, gone)), `${gone} is not bundled`);
  }
  for (const file of readdirSync(search).filter((name) => name.endsWith(".ts"))) {
    assert.ok(!readFileSync(join(search, file), "utf8").includes("CYPHER-RUNTIME-PATCH"), `${file} is unpatched`);
  }
  const runtime = JSON.parse(readFileSync(join(stage, "runtime.json"), "utf8"));
  assert.ok(runtime.plugins["pi-web-search"], "pi-web-search is still a bundled plugin");
  assert.equal(runtime.plugins["pi-claude-bridge"], undefined);
  assert.equal(runtime.plugins["pi-web-search-claude-bridge"], undefined);
});

test("a conversation model with native search searches with itself", async () => {
  assert.equal(await getWebSearchModel(context(GPT)), GPT);
});

test("a model without native search gets pi-web-search's own answer, never another model", async () => {
  for (const model of [GATEWAY, CLAUDE]) {
    const result = await webSearch("call-1", { query: "anything" }, new AbortController().signal, undefined, context(model));
    assert.equal(result.details.error, "unsupported_model", JSON.stringify(result.details));
  }
  assert.equal(process.env.PI_WEB_SEARCH_CONFIG, undefined, "nothing points it at a fallback model");
});
