// Integration test for the prompt-options patch: the real pi-agent-squad,
// loaded through Pi's own extension loader. It checks the prompt Pi renders
// from the squad's prompt options: its section is appended, once, and the rest
// of the prompt (the project's context files) is kept, where a replaced prompt
// used to drop it (and, until phase 4b, pi-claude-bridge forwarded none of a
// replaced prompt to Claude Code). No network, provider or session.
//
// Run against a staged runtime whose squad is already patched:
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test <this file>
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";
import { pathToFileURL } from "node:url";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");
const modules = join(stage, "npm", "node_modules");
/** A package's single declared extension entry, as Pi resolves it. */
function extensionEntry(name) {
  const [entry, ...rest] = JSON.parse(readFileSync(join(modules, name, "package.json"), "utf-8")).pi.extensions;
  assert.deepEqual(rest, [], `${name} declares more than one extension`);
  return join(modules, name, entry);
}
const SQUAD = extensionEntry("pi-agent-squad");

// Keep Pi and every extension off the real agent directory.
const scratch = mkdtempSync(join(tmpdir(), "pi-agent-squad-prompt-options-"));
process.env.PI_CODING_AGENT_DIR = join(scratch, "agent");
after(() => rmSync(scratch, { recursive: true, force: true }));

// The loader is not part of Pi's package exports; its own extension host uses it.
const pi = await import(
  pathToFileURL(join(modules, "@earendil-works/pi-coding-agent", "dist", "core", "extensions", "index.js")).href
);

const ORCHESTRATOR = "# You are the Orchestrator";
const GUARD = "# Subagent Usage Policy: Automatic Delegation Disabled";

/** One agent start with `/orchestrate` in `mode`: the prompt Pi renders. */
async function agentStart({ orchestrate }) {
  const cwd = mkdtempSync(join(scratch, "cwd-"));
  const runtime = pi.createExtensionRuntime();
  const loaded = await pi.loadExtensions([SQUAD], cwd, undefined, runtime);
  assert.deepEqual(loaded.errors, []);

  const entries = orchestrate === undefined
    ? []
    : [{ type: "custom", customType: "orchestrator-mode", data: { enabled: orchestrate } }];
  const sessionManager = { getEntries: () => entries, getSessionId: () => "prompt-options" };
  const runner = new pi.ExtensionRunner(loaded.extensions, runtime, cwd, sessionManager, undefined);
  const errors = [];
  runner.onError((error) => errors.push(error));

  const result = await runner.emitBeforeAgentStart({ messageType: "user", prompt: "hello" }, {
    cwd,
    selectedTools: ["read"],
    contextFiles: [{ path: join(cwd, "AGENTS.md"), content: "project rules" }],
  });
  // What AgentSession hands the provider, and what ctx.getSystemPrompt() reads.
  const options = result.systemPromptOptions;
  let rendered;
  const probe = await pi.loadExtensionFromFactory((api) => {
    api.on("before_agent_start", (event) => {
      rendered = event.systemPrompt;
    });
  }, cwd, undefined, runtime);
  await new pi.ExtensionRunner([probe], runtime, cwd, sessionManager, undefined)
    .emitBeforeAgentStart({ messageType: "user", prompt: "hello" }, options);
  runner.getSystemPromptFn = () => rendered;
  await runner.emit({ type: "agent_start" });
  assert.deepEqual(errors, []);

  return { rendered, options };
}

const count = (text, needle) => text.split(needle).length - 1;

test("/orchestrate on appends the orchestrator prompt and keeps the rest", async () => {
  const { rendered, options } = await agentStart({ orchestrate: true });
  assert.equal(options.forceSystemPrompt, undefined);
  assert.equal(count(rendered, ORCHESTRATOR), 1);
  assert.ok(rendered.includes("project rules"));
  assert.ok(!rendered.includes(GUARD));
});

test("/orchestrate off keeps the delegation guard", async () => {
  const { rendered, options } = await agentStart({ orchestrate: false });
  assert.equal(options.forceSystemPrompt, undefined);
  assert.equal(count(rendered, GUARD), 1);
  assert.ok(rendered.includes("project rules"));
  assert.ok(!rendered.includes(ORCHESTRATOR));
});

test("the default (never toggled) is the delegation guard", async () => {
  const { rendered } = await agentStart({ orchestrate: undefined });
  assert.equal(count(rendered, GUARD), 1);
  assert.ok(!rendered.includes(ORCHESTRATOR));
});

test("after an earlier extension forces the prompt, the section still lands in it", async () => {
  const cwd = mkdtempSync(join(scratch, "cwd-"));
  const runtime = pi.createExtensionRuntime();
  const forcer = await pi.loadExtensionFromFactory((api) => {
    api.on("before_agent_start", () => ({ systemPrompt: "forced by an earlier extension" }));
  }, cwd, undefined, runtime);
  const loaded = await pi.loadExtensions([SQUAD], cwd, undefined, runtime);
  const runner = new pi.ExtensionRunner([forcer, ...loaded.extensions], runtime, cwd, { getEntries: () => [] }, undefined);
  const { systemPromptOptions } = await runner.emitBeforeAgentStart({ messageType: "user", prompt: "hello" }, { cwd });
  assert.ok(systemPromptOptions.forceSystemPrompt.startsWith("forced by an earlier extension\n\n"));
  assert.equal(count(systemPromptOptions.forceSystemPrompt, GUARD), 1);
});

test("an --append-system-prompt orchestrator is not appended twice", async () => {
  const cwd = mkdtempSync(join(scratch, "cwd-"));
  const runtime = pi.createExtensionRuntime();
  const loaded = await pi.loadExtensions([SQUAD], cwd, undefined, runtime);
  const runner = new pi.ExtensionRunner(loaded.extensions, runtime, cwd, { getEntries: () => [] }, undefined);
  const { systemPromptOptions } = await runner.emitBeforeAgentStart({ messageType: "user", prompt: "hello" }, {
    cwd,
    appendSystemPrompt: `${ORCHESTRATOR}\n\nfrom the command line`,
  });
  assert.equal(systemPromptOptions.appendSystemPrompt, `${ORCHESTRATOR}\n\nfrom the command line`);
});
