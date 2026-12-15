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
// - Fake SDK adapter (phase 2): the Claude driver's real policy host adapter
//   (claude-driver/claude-host.ts) called as Claude Code calls it — PreToolUse,
//   then canUseTool after its `ask` — with Claude Code's vocabulary (the
//   vector's `pairs`); Cypher's own tools then run their handler through the
//   real SDK adapter (tools/sdk.ts). Owner dialogs go out as `policyAsk`
//   questions and are answered by the replay's dialog.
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


/** A dialog's title with the card's "Requested by" value blanked: the adapter names its runtime, the library alone none (card.ts). */
function anyRequester(title) {
  return title.replace(/(\{"text":"(?:Requested by: |请求方：)","label":true\},\{"text":)"[^"]*"/g, '$1"…"');
}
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
// The Claude half's modules, loaded before any test is declared (a top-level await after one would let the
// root's `after` clean the machine up before the later tests run).
const { ClaudePolicy, ClaudeChatHost } = await import("../claude-driver/claude-host.ts");
const { ProcessGroups } = await import("../claude-driver/pgroups.ts");
const { sdkServer } = await import("./sdk.ts");
const { checkedTools, decideCommand } = await import("./checked-tools.ts");
const { AgyPolicy } = await import("../agy-driver/policy-host.ts");
const { z } = await import("zod");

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

/** The pair naming agy's tool for a Pi tool (the vector's `pairs`, `agy` column). */
function agyPair(tool) {
  const pair = vector.pairs.find((entry) => entry.pi === tool);
  assert.ok(pair && "agy" in pair, `${tool} has an agy column`);
  return pair;
}

/** The same call in agy's vocabulary: renamed args (`agyArgs`), and Pi's `escalate` as agy's sandbox bypass (`agyEscalate`). */
function agyCall({ tool, input }) {
  const pair = agyPair(tool);
  const mapped = {};
  for (const [key, value] of Object.entries(input)) {
    if (key === "escalate" && pair.agyEscalate) {
      mapped[pair.agyEscalate.flag] = true;
      if (value?.label) mapped[pair.agyEscalate.label] = value.label;
      continue;
    }
    mapped[pair.agyArgs?.[key] ?? key] = value;
  }
  return { tool: pair.agy, input: mapped };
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
    // The same owner question, word for word; only the adapter knows the call's id (its machine-readable line carries it)
    // and who asks (the card's "Requested by" row: its runtime and model).
    const asked = expect.questions.map((question) => ({ ...question, title: anyRequester(question.title.replace(`,"toolCallId":"call-parity"`, "")) }));
    const library = expectation(direct, direct.dialogs).questions.map((question) => ({ ...question, title: anyRequester(question.title) }));
    if (JSON.stringify(asked) !== JSON.stringify(library)) failures.push(`${label}: the Pi adapter asks the owner differently from the library`);
    written.push({ source: { id: item.id, probe: probe?.why ?? null }, pi: call, claude: claudeCall(call), agy: { tool: agyPair(call.tool).agy }, expect });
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
    assert.deepEqual(row.agy, want.agy, `${label}: the agy call`);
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

// --- The fake SDK half (phase 2): PreToolUse, then canUseTool, with Claude Code's vocabulary --------


/**
 * One row through the Claude adapter, as Claude Code calls it: the PreToolUse hook for every call,
 * canUseTool after its `ask`, and for Cypher's own tools the SDK server's handler (tools/sdk.ts over
 * the same checked tools). Every owner dialog leaves as a `policyAsk` question and is answered by the
 * replay's dialog (Deny), through the question the engine would show.
 */
async function throughClaude(m, item, probe, claude, pi) {
  const prepared = m.prepare(item, probe);
  const id = "call-parity";
  const permissions = prepared.permissions;
  permissions.useHost(new ClaudeChatHost(() => prepared.branch));
  permissions.reload(prepared.cwd, prepared.branch);
  const asked = [];
  const policy = new ClaudePolicy({
    cwd: prepared.cwd,
    permissions: () => permissions,
    branch: () => prepared.branch,
    complete: prepared.ctx.complete,
    // The engine's side: the question as the owner sees it, answered by the replay's dialog.
    async ask(question) {
      asked.push(question);
      const title = question.permission ? `${question.question}\ncypher-permission: ${JSON.stringify(question.permission)}` : question.question;
      const label = await prepared.ctx.ui.select(title, question.options);
      return label === undefined ? undefined : [label];
    },
  });
  const before = permissions.grants.all().filter((grant) => grant.scope !== "once").length;
  const name = claude.tool;
  const input = JSON.parse(m.expand(JSON.stringify(claude.input ?? pi.input)));
  const hook = await policy.preToolUse({ hook_event_name: "PreToolUse", tool_name: name, tool_input: input }, id);
  const verdict = hook.hookSpecificOutput?.permissionDecision;
  assert.ok(["allow", "deny", "ask"].includes(verdict), `${name}: the hook always decides`);
  let ok = verdict === "allow";
  if (verdict === "ask") ok = (await policy.canUseTool(name, input, { toolUseID: id, signal: new AbortController().signal })).behavior === "allow";
  if (ok && name.startsWith("mcp__cypher__")) {
    // The tool's handler decides at execution, as on Pi; through the real SDK adapter.
    const handlers = new Map();
    let details;
    const groups = new ProcessGroups({ pidFile: join(scratch, "pids.jsonl"), onReaped() {} });
    const chat = {
      cwd: prepared.cwd,
      permissions: () => permissions,
      request: (signal, toolUseId) => policy.request(signal, toolUseId),
      branch: () => prepared.branch,
      shell: () => ({ shellPath, shell: shellPath }),
      factoryContext: { cwd: prepared.cwd },
      bashOperations: (toolUseId) => groups.operations(toolUseId, shellPath),
    };
    sdkServer(
      { z, tool: (toolName, _description, _shape, handler) => handlers.set(toolName, handler), createSdkMcpServer: (options) => ({ type: "sdk", name: options.name, instance: {} }) },
      checkedTools(),
      { chatFor: () => chat, result: (_id, result) => (details = result.details) },
    );
    const handler = handlers.get(name.slice("mcp__cypher__".length));
    assert.ok(handler, `${name} is offered on Claude`);
    await handler(input, { _meta: { "claudecode/toolUseId": id }, signal: new AbortController().signal });
    ok = details?.cypherPermissions?.outcome !== "denied";
  }
  return { got: m.outcomeOf(prepared, { ok }, before), asked };
}

test("policy calls: the fake SDK adapter (PreToolUse → canUseTool, Claude Code's vocabulary) reaches the same", async () => {
  const rows = rowsOf();
  assert.equal(vector.cases.length, rows.length, "one vector row per replay case and probe");
  // A machine of its own, as fresh as the Pi half's: what one half's chats leave in the agent dir is not the other's.
  const own = createMachine();
  after(() => own.cleanup());
  const failures = [];
  let matched = 0;
  const only = process.env.POLICY_CALLS_ONLY ? new Set(process.env.POLICY_CALLS_ONLY.split(",").map(Number)) : undefined;
  for (const [index, { item, probe }] of rows.entries()) {
    if (only && !only.has(item.id)) {
      matched++;
      continue;
    }
    const want = vector.cases[index];
    const label = `#${item.id}${probe ? ` probe "${probe.why}"` : ""}`;
    const { got, asked } = await throughClaude(own, item, probe, want.claude, want.pi);
    const expect = expectation(got, got.dialogs);
    const before = failures.length;
    if (expect.outcome !== want.expect.outcome) failures.push(`${label}: ${expect.outcome}, the vector says ${want.expect.outcome}`);
    if (JSON.stringify(expect.reason) !== JSON.stringify(want.expect.reason)) failures.push(`${label}: reason ${JSON.stringify(expect.reason)}, the vector says ${JSON.stringify(want.expect.reason)}`);
    const shape = (questions) => questions.map((question) => ({ headline: question.title.split("\n")[0], options: question.options }));
    if (JSON.stringify(shape(expect.questions)) !== JSON.stringify(shape(want.expect.questions))) failures.push(`${label}: the owner's question differs from the vector's`);
    // Word for word with the library alone, in this run (as the Pi half).
    const direct = await own.replay(item, probe);
    const strip = (questions) => questions.map((question) => ({ ...question, title: anyRequester(question.title.replace(`,"toolCallId":"call-parity"`, "")) }));
    if (JSON.stringify(strip(expect.questions)) !== JSON.stringify(strip(expectation(direct, direct.dialogs).questions))) failures.push(`${label}: the Claude adapter asks the owner differently from the library`);
    // What leaves for the engine: one policyAsk question per dialog, the mark line gone, permission filled in.
    for (const question of asked) if (/cypher-permission: /.test(question.question)) failures.push(`${label}: a policyAsk question still carries the mark line`);
    if (failures.length === before) matched++;
  }
  assert.deepEqual(failures, []);
  assert.equal(matched, rows.length);
  console.log(`fake SDK adapter: ${matched}/${rows.length} rows match the vector and the Pi half`);
});

// --- The agy half: the plugin's hook (allow/deny/ask → auto_approve/deny/force_ask), then request_permission ----

/**
 * One row through the agy host adapter, as agy calls it: the PreToolUse hook for every call
 * (`AgyPolicy.hook`), request_permission after its `force_ask` (`canUseTool`, the recorded decision),
 * and for Cypher's own tools (`mcp_cypher_<tool>`) the checked tool's handler, as the MCP bridge
 * runs it in the driver. Owner dialogs are answered by the replay's dialog, as in the Claude half.
 */
const agyGroups = new ProcessGroups({ pidFile: join(scratch, "agy-pids.jsonl"), onReaped() {} });

async function throughAgy(m, item, probe, pi) {
  const prepared = m.prepare(item, probe);
  const id = "call-parity";
  const permissions = prepared.permissions;
  permissions.useHost(new ClaudeChatHost(() => prepared.branch));
  permissions.reload(prepared.cwd, prepared.branch);
  const asked = [];
  const policy = new AgyPolicy({
    cwd: prepared.cwd,
    permissions: () => permissions,
    branch: () => prepared.branch,
    complete: prepared.ctx.complete,
    decideCommand,
    async ask(question) {
      asked.push(question);
      const title = question.permission ? `${question.question}\ncypher-permission: ${JSON.stringify(question.permission)}` : question.question;
      const label = await prepared.ctx.ui.select(title, question.options);
      return label === undefined ? undefined : [label];
    },
  });
  const before = permissions.grants.all().filter((grant) => grant.scope !== "once").length;
  const call = agyCall(pi);
  const input = JSON.parse(m.expand(JSON.stringify(call.input)));
  const hook = await policy.hook(id, call.tool, input);
  assert.ok(["auto_approve", "deny", "force_ask"].includes(hook.decision), `${call.tool}: the hook always decides`);
  let ok = hook.decision === "auto_approve";
  if (hook.decision === "force_ask") ok = (await policy.canUseTool(call.tool, input, { toolUseID: id, signal: new AbortController().signal })).behavior === "allow";
  if (ok && call.tool.startsWith("mcp_cypher_")) {
    const name = call.tool.slice("mcp_cypher_".length);
    const tool = checkedTools().find((entry) => entry.name === name);
    assert.ok(tool, `${name} is a Cypher tool`);
    const chat = {
      cwd: prepared.cwd,
      permissions: () => permissions,
      request: (signal, toolUseId) => policy.request(signal, toolUseId),
      branch: () => prepared.branch,
      shell: () => ({ shellPath, shell: shellPath }),
      factoryContext: { cwd: prepared.cwd, sessionManager: { getSessionId: () => "parity", getSessionFile: () => undefined, getBranch: () => prepared.branch } },
      // As the agy driver's chat (driver.ts toolChat): bash in a recorded process group, here the shell that runs nothing.
      bashOperations: (toolUseId) => agyGroups.operations(toolUseId, shellPath),
      predecided: (toolUseId) => policy.takePredecided(toolUseId),
    };
    const result = await tool.handler(input, { toolUseId: id, chat, signal: new AbortController().signal });
    ok = result?.details?.cypherPermissions?.outcome !== "denied";
  }
  return { got: m.outcomeOf(prepared, { ok }, before), asked, call };
}

test("policy calls: the agy adapter (hook → request_permission, agy's vocabulary) reaches the same", async () => {
  const rows = rowsOf();
  assert.equal(vector.cases.length, rows.length, "one vector row per replay case and probe");
  const own = createMachine();
  after(() => own.cleanup());
  const failures = [];
  let matched = 0;
  let skipped = 0;
  const only = process.env.POLICY_CALLS_ONLY ? new Set(process.env.POLICY_CALLS_ONLY.split(",").map(Number)) : undefined;
  for (const [index, { item, probe }] of rows.entries()) {
    const want = vector.cases[index];
    if ((only && !only.has(item.id)) || !want.agy?.tool) {
      if (!want.agy?.tool) skipped++;
      matched++;
      continue;
    }
    const label = `#${item.id}${probe ? ` probe "${probe.why}"` : ""}`;
    const { got, asked } = await throughAgy(own, item, probe, want.pi);
    const expect = expectation(got, got.dialogs);
    const before = failures.length;
    if (expect.outcome !== want.expect.outcome) failures.push(`${label}: ${expect.outcome}, the vector says ${want.expect.outcome}`);
    if (JSON.stringify(expect.reason) !== JSON.stringify(want.expect.reason)) failures.push(`${label}: reason ${JSON.stringify(expect.reason)}, the vector says ${JSON.stringify(want.expect.reason)}`);
    const shape = (questions) => questions.map((question) => ({ headline: question.title.split("\n")[0], options: question.options }));
    if (JSON.stringify(shape(expect.questions)) !== JSON.stringify(shape(want.expect.questions))) failures.push(`${label}: the owner's question differs from the vector's`);
    for (const question of asked) if (/cypher-permission: /.test(question.question)) failures.push(`${label}: a policyAsk question still carries the mark line`);
    if (failures.length === before) matched++;
  }
  assert.deepEqual(failures, []);
  assert.equal(matched, rows.length);
  console.log(`agy adapter: ${matched - skipped}/${rows.length} rows match the vector (${skipped} have no agy tool)`);
});
