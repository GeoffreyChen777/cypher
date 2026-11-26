// The parity suite (docs/design/runtimes.md §5.3): every case of the audit
// replay (extensions/cypher-permissions-replay/audit-2026-11.json, each probe
// too) is put through a runtime adapter's tool-call path, and must end with
// the outcome, reason class and owner question that
// protocol/vectors/policy-calls-v1.json records for it.
//
// - Pi adapter (phase 1): the permission extension's real Pi adapter
//   (extensions/cypher-permissions.ts `installPermissions`, the checked tools
//   through tools/pi.ts) around the replay machine's chat: the registered
//   tool's `execute` for Cypher's own tools, with Pi's ExtensionContext faked
//   (dialogs answered "Deny", the reviewing model stubbed through
//   `modelRegistry.stream`, a shell that runs nothing). The same case through
//   the library's entry point directly (the replay, `machine.replay`) must
//   agree: the adapter adds no decision of its own.
// - Fake SDK adapter (phase 2): PreToolUse then canUseTool with Claude Code's
//   vocabulary (the vector's `pairs`); skipped until tools/sdk.ts exists.
//
//   CYPHER_PI_RUNTIME_STAGE=<stage> <stage>/bin/node --test <this file>
// POLICY_CALLS_WRITE=1 rewrites the vector's cases from the Pi adapter (review the diff).
import assert from "node:assert/strict";
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { after, test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";

const stage = process.env.CYPHER_PI_RUNTIME_STAGE;
assert.ok(stage, "CYPHER_PI_RUNTIME_STAGE must point at a staged Pi runtime");
// Hermetic: run from inside a Cypher chat, the adapter would ask that chat's engine for the
// owner's words and level (CYPHER_CHAT_ID, CYPHER_ENGINE_CLIENT_MODULE) and decide by them.
for (const key of Object.keys(process.env)) if (key.startsWith("CYPHER_") && key !== "CYPHER_PI_RUNTIME_STAGE") delete process.env[key];
const here = dirname(fileURLToPath(import.meta.url));
const vectorPath = join(here, "..", "..", "protocol", "vectors", "policy-calls-v1.json");
const vector = JSON.parse(readFileSync(vectorPath, "utf8"));

// The extension's own imports, from the staged Pi (what Pi's loader aliases them to).
const piEntry = pathToFileURL(join(stage, "pi", "dist", "index.js")).href;
const fromStage = pathToFileURL(join(stage, "npm", "package.json")).href;
registerHooks({
  resolve(specifier, context, next) {
    if (specifier === "@earendil-works/pi-coding-agent") return { url: piEntry, shortCircuit: true };
    try {
      return next(specifier, context);
    } catch (error) {
      // A package the stage's npm tree holds (typebox, and Pi's own dependencies).
      if (error?.code !== "ERR_MODULE_NOT_FOUND" || specifier.startsWith(".") || specifier.startsWith("/") || specifier.includes(":")) throw error;
      return next(specifier, { ...context, parentURL: fromStage });
    }
  },
});

const { installPermissions } = await import("../extensions/cypher-permissions.ts");
const { createMachine, fixture } = await import("../extensions/cypher-permissions-replay/harness.mjs");

const scratch = mkdtempSync(join(tmpdir(), "cypher-policy-calls-"));
// A shell that runs nothing: an approved command must not run on this machine.
const shellPath = join(scratch, "no-shell");
writeFileSync(shellPath, "#!/bin/sh\necho 'parity: not run'\n");
chmodSync(shellPath, 0o755);
const machine = createMachine();
after(() => {
  machine.cleanup();
  rmSync(scratch, { recursive: true, force: true });
});

/** The rows the vector lists: every case and each of its probes, in the fixture's order. */
function rowsOf() {
  return fixture.cases.flatMap((item) => [undefined, ...(item.probes ?? [])].map((probe) => ({ item, probe })));
}

/** The Pi call a case makes: the tool Cypher registers and its arguments (placeholders as in the fixture). */
function piCall(item, probe) {
  if (item.capability === "escalate") return { tool: "bash", input: { command: probe?.command ?? item.command, escalate: { label: "replay" } } };
  if (item.tool === "request_permission") return { tool: "request_permission", input: { capability: item.capability, paths: item.paths } };
  assert.equal(item.paths.length, 1, `#${item.id}: a file tool call names one path`);
  const path = item.paths[0];
  if (item.tool === "grep") return { tool: "grep", input: { pattern: "replay", path } };
  if (item.tool === "find") return { tool: "find", input: { pattern: "*", path } };
  return { tool: item.tool, input: { path } };
}

/** The same call in Claude Code's vocabulary (the vector's `pairs`, D3); `input` only where an argument is renamed. */
function claudeCall({ tool, input }) {
  const pair = vector.pairs.find((entry) => entry.pi === tool);
  assert.ok(pair, `${tool} has a pair`);
  const mapped = {};
  for (const [key, value] of Object.entries(input)) mapped[pair.args?.[key] ?? key] = value;
  return JSON.stringify(mapped) === JSON.stringify(input) ? { tool: pair.claude } : { tool: pair.claude, input: mapped };
}

const expandDeep = (value) => JSON.parse(machine.expand(JSON.stringify(value)));

/** Pi's ExtensionContext for a prepared chat: the replay's dialogs and stubbed model, through Pi's own shapes. */
function piContext(prepared) {
  return {
    cwd: prepared.cwd,
    hasUI: true,
    ui: prepared.ctx.ui,
    signal: undefined,
    abort() {},
    sessionManager: { getBranch: () => prepared.branch },
    model: { provider: "stub", id: "stub-judge" },
    modelRegistry: {
      find: () => undefined,
      stream(_model, request, options) {
        const text = prepared.ctx.complete(request.systemPrompt, request.messages[0].content, options?.signal);
        return {
          async *[Symbol.asyncIterator]() {},
          result: async () => ({ stopReason: "stop", content: [{ type: "text", text: await text }] }),
        };
      },
    },
  };
}

/** A Pi that keeps what the extension registers. */
function fakePi() {
  const tools = new Map();
  const handlers = new Map();
  return {
    tools,
    handlers,
    api: {
      registerTool: (tool) => tools.set(tool.name, tool),
      registerCommand() {},
      on: (event, handler) => handlers.set(event, handler),
      appendEntry() {},
      getSettings: () => ({ shellPath }),
    },
  };
}

/** One row through the Pi adapter: the registered tool's `execute`, as Pi calls it. */
async function throughPi(item, probe) {
  const prepared = machine.prepare(item, probe);
  const pi = fakePi();
  installPermissions(pi.api, () => prepared.permissions);
  const call = piCall(item, probe);
  const tool = pi.tools.get(call.tool);
  assert.ok(tool, `${call.tool} is registered`);
  const before = prepared.permissions.grants.all().filter((grant) => grant.scope !== "once").length;
  let result;
  try {
    result = await tool.execute("call-parity", expandDeep(call.input), undefined, undefined, piContext(prepared));
  } catch (error) {
    // Approved, then the tool itself failed on the fake machine (no Landstrip binary): the decision stands.
    result = { content: [{ type: "text", text: String(error) }], threw: true };
  }
  const refused = result?.details?.cypherPermissions?.outcome === "denied";
  return { call, got: machine.outcomeOf(prepared, { ok: !refused }, before) };
}

/** The vector's form of an outcome. */
function expectation(got, dialogs) {
  return {
    outcome: got.outcome,
    reason: { decidedBy: got.audit.decidedBy ?? null, tier: got.tier ?? null, kind: got.kind ?? null },
    questions: dialogs.map((dialog) => ({ title: machine.plain(String(dialog.title)), options: dialog.options })),
  };
}

test("policy calls: every pair names a Pi tool and its Claude Code twin (D3)", () => {
  const pi = new Set(vector.pairs.map((pair) => pair.pi));
  for (const tool of ["bash", "read", "write", "edit", "ls", "find", "grep", "request_permission"]) assert.ok(pi.has(tool), tool);
  assert.equal(vector.pairs.find((pair) => pair.pi === "read").claude, "Read");
  assert.equal(vector.pairs.find((pair) => pair.pi === "find").claude, "Glob");
  assert.equal(vector.pairs.find((pair) => pair.pi === "grep").claude, "mcp__cypher__grep");
  assert.equal(vector.pairs.find((pair) => pair.pi === "bash").claude, "mcp__cypher__bash");
});

test("policy calls: the Pi adapter reaches the vector's outcome, reason class and owner question for every replay case", async () => {
  const rows = rowsOf();
  const written = [];
  const failures = [];
  for (const { item, probe } of rows) {
    const { call, got } = await throughPi(item, probe);
    const expect = expectation(got, got.dialogs);
    // The library alone, as the replay runs it: the adapter adds no decision of its own.
    const direct = await machine.replay(item, probe);
    const label = `#${item.id}${probe ? ` probe "${probe.why}"` : ""}`;
    if (direct.outcome !== got.outcome || direct.tier !== got.tier || direct.kind !== got.kind || direct.audit.decidedBy !== got.audit.decidedBy) {
      failures.push(`${label}: Pi adapter ${got.outcome}/${got.tier}/${got.kind}, library ${direct.outcome}/${direct.tier}/${direct.kind}`);
    }
    // The same owner question, word for word; only the adapter knows the call's id (its machine-readable line carries it).
    const asked = expect.questions.map((question) => ({ ...question, title: question.title.replace(`,"toolCallId":"call-parity"`, "") }));
    if (JSON.stringify(asked) !== JSON.stringify(expectation(direct, direct.dialogs).questions)) failures.push(`${label}: the Pi adapter asks the owner differently from the library`);
    written.push({ source: { id: item.id, probe: probe?.why ?? null }, pi: call, claude: claudeCall(call), expect });
  }
  if (process.env.POLICY_CALLS_WRITE === "1") {
    writeFileSync(vectorPath, `${JSON.stringify({ ...vector, cases: written }, null, 1)}\n`);
    assert.deepEqual(failures, []);
    return;
  }
  assert.equal(vector.cases.length, rows.length, "one vector row per replay case and probe");
  for (const [index, row] of written.entries()) {
    const want = vector.cases[index];
    const label = `#${row.source.id}${row.source.probe ? ` probe "${row.source.probe}"` : ""}`;
    assert.deepEqual(row.source, want.source, `${label}: the vector's rows follow the fixture`);
    assert.deepEqual(row.pi, want.pi, `${label}: the Pi call`);
    assert.deepEqual(row.claude, want.claude, `${label}: the Claude call`);
    if (row.expect.outcome !== want.expect.outcome) failures.push(`${label}: ${row.expect.outcome}, the vector says ${want.expect.outcome}`);
    if (JSON.stringify(row.expect.reason) !== JSON.stringify(want.expect.reason)) failures.push(`${label}: reason ${JSON.stringify(row.expect.reason)}, the vector says ${JSON.stringify(want.expect.reason)}`);
    // Against the vector: how many questions, each one's headline and its options. The full text is
    // compared with the library's in this same run (above): a question's notes can read the host
    // (#136's floor note differs where the process list is hidden, as in the agent sandbox).
    const shape = (questions) => questions.map((question) => ({ headline: question.title.split("\n")[0], options: question.options }));
    if (JSON.stringify(shape(row.expect.questions)) !== JSON.stringify(shape(want.expect.questions))) failures.push(`${label}: the owner's question differs from the vector's`);
  }
  assert.deepEqual(failures, []);
});

test(
  "policy calls: the fake SDK adapter (PreToolUse → canUseTool, Claude Code's vocabulary) reaches the same",
  { skip: "phase 2: the Claude driver's tool adapter (tools/sdk.ts) and its policy hooks are not built yet (docs/design/runtimes.md §13)" },
  () => {},
);
