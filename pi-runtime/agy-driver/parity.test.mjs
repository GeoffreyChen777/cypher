// Parity tests for Antigravity driver: per-chat sidecar persistence, subagent commands &
// delegation notes, durable outbox recovery, prompt blocks + /explain + /scripts (codemode),
// and ChatTranslation (input + step + final reply). Runs in-process with a fake ACP client (no
// Unix domain sockets needed, no sleeps).
import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";

import { chatModes } from "../claude-driver/chat-modes.ts";
import { ChatTranslation } from "../claude-driver/translation.ts";
import { FILE_REFERENCES } from "../features/prompt-blocks.ts";
import { CODEMODE_TOOL } from "../tools/codemode.ts";
import { ORCHESTRATOR_PROMPT_MARKER } from "../tools/subagent.ts";
import { Driver } from "./driver.ts";
import { ANTIGRAVITY_PROVIDER } from "./judge.ts";
import { agySubagents } from "./subagents.ts";
import { translationPayload } from "../features/translation.ts";

// Hermetic: never talk to the hosting Cypher engine's socket from unit tests.
delete process.env.CYPHER_ENGINE_CLIENT_MODULE;
delete process.env.CYPHER_ENGINE_SOCKET;

const scratch = mkdtempSync(join(tmpdir(), "agy-parity-test-"));
after(() => rmSync(scratch, { recursive: true, force: true }));

const fakeExplain = {
  STATE_ENTRY_TYPE: "cypher-explain.state",
  EXPLAIN_TITLE: "Session Explainer",
  sessionState(entries) {
    let state = { enabled: false };
    for (const entry of entries) {
      if (entry?.type === "custom" && entry.customType === "cypher-explain.state" && entry.data) {
        state = { enabled: Boolean(entry.data.enabled), ...(entry.data.focus ? { focus: entry.data.focus } : {}) };
      }
    }
    return state;
  },
  parseArgs(args) {
    const trimmed = args.trim();
    if (!trimmed) return { action: "on" };
    if (trimmed === "off") return { action: "off" };
    if (trimmed === "status") return { action: "status" };
    return { action: "on", focus: trimmed };
  },
  firstPrompt(focus) {
    return focus ? `Write the explainer focusing on: ${focus}` : "Write the explainer now.";
  },
  trackingBlock(focus) {
    return `<cypher_explain>${focus ? `focus=${focus}` : "default"}</cypher_explain>`;
  },
  statusText(state) {
    return state.enabled ? `Explainer is on${state.focus ? ` (${state.focus})` : ""}.` : "Explainer is off.";
  },
  STOPPED_TEXT: "Explainer turned off.",
};

/** Minimal fake CodemodeApi (matches claude-driver/chat-modes.test.mjs; no QuickJS npm dependency). */
const fakeCodemodeApi = {
  CodemodeSandbox: class {
    constructor(options) {
      this.options = options;
    }
    async execute(code, { signal, store }) {
      const output = [];
      const writes = { set: {}, delete: [] };
      const tools = Object.fromEntries(this.options.tools.map((tool) => [tool.name, (args) => tool.execute(args, { signal })]));
      const text = (value) => output.push({ type: "text", text: typeof value === "string" ? value : JSON.stringify(value) });
      const log = { log: (...args) => output.push({ type: "text", text: args.join(" "), console: true }) };
      const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
      try {
        const value = await new AsyncFunction("tools", "text", "console", "store", "load", code)(
          tools,
          text,
          log,
          (key, value) => (writes.set[key] = value),
          (key) => store[key],
        );
        return { ok: true, value, output, calls: [], storeWrites: writes };
      } catch (error) {
        return { ok: false, error: { kind: "script", name: error.name, message: error.message, stack: `${error.name}: ${error.message}` }, output, calls: [] };
      }
    }
    async close() {}
  },
  parseCodemodeSource: (input) => ({ code: input, options: {} }),
  renderToolSample: (tool) => `declare function ${tool.name}(args: object): unknown;`,
  toCodemodeIdentifier: (name) => name.replace(/[^A-Za-z0-9_$]/g, "_"),
};

const idleEngine = async () => ({
  async call() {
    return {};
  },
  async *subscribe() {},
  close() {},
});

/**
 * Construct a Driver wired with real `agySubagents`, `chatModes`, `codemode`, sidecar, and
 * optional `translation`, but replacing `listen()` + `open()` with a deterministic in-process
 * fake ACP connection so tests run cleanly inside restricted sandboxes without Unix sockets.
 */
async function createInProcessDriver({
  sidecarFile,
  persistSession = true,
  toolsConfig,
  codemodeTools,
  contextFiles = [],
  chatRendering = "<chat_rendering>Render cleanly.</chat_rendering>",
  translation,
  agentDirs,
  onPrompt,
} = {}) {
  const frames = [];
  const prompts = [];
  let openedAppend = "";
  const write = (frame) => frames.push(frame);
  const subagents = agySubagents({
    agentDirs: agentDirs ?? (() => []),
    write,
    env: { CYPHER_CHAT_ID: "chat-parity" },
    connect: idleEngine,
    messageRoot: join(scratch, `msg-${Math.random().toString(36).slice(2)}`),
  });
  const modes = chatModes({
    modules: { chatRendering, explain: fakeExplain },
    contextFiles: () => contextFiles,
    toolPrefix: "mcp_cypher_",
  });
  const plugins = join(scratch, "plugins");
  mkdirSync(join(plugins, "cypher-antigravity"), { recursive: true });
  writeFileSync(join(plugins, "cypher-antigravity", "plugin.json"), JSON.stringify({ version: "1.0.3" }));

  const echoTool = {
    name: "echo",
    label: "Echo",
    description: "Echo input",
    parameters: { type: "object", properties: { text: { type: "string" } } },
    async handler(args) {
      return { content: [{ type: "text", text: `echo:${args.text}` }] };
    },
  };

  let driver;
  driver = new Driver({
    write,
    node: process.execPath,
    hookBridge: "/dev/null",
    mcpBridge: "/dev/null",
    pluginsDir: plugins,
    sidecarFile,
    modes,
    codemode: fakeCodemodeApi,
    started: subagents.started,
    promptSection: subagents.promptSection,
    note: (self) => [subagents.note(self), modes.note(self)].filter(Boolean).join("\n\n") || undefined,
    command: subagents.command,
    closed: () => subagents.closed(),
    ...(translation ? { translation } : {}),
    tools: async (config, self) => [echoTool, ...subagents.tools(config, self)],
    ...(codemodeTools ? { codemodeTools } : {}),
    permissions: () => ({
      status: { available: true },
      level: "standard",
      enforcing: true,
      floorOnly: false,
      config: { judge: {} },
      audit: { write() {} },
      useHost() {},
      reload() {},
      setTurn() {},
      async syncLevel() {},
      async gateTool() {
        return undefined;
      },
    }),
  });

  // Bypass Unix socket listen & subprocess launch with an in-process ACP stub.
  driver.listen = async () => {};
  driver.open = async () => {
    openedAppend = driver.addendum();
    driver.sessionId = "agy-sess-1";
    driver.sessions.add("agy-sess-1");
    driver.mapper.sessionId = "agy-sess-1";
    let rpcSeq = 0;
    driver.acp = {
      isClosed: false,
      request(method, params, onId, callbacks) {
        const id = ++rpcSeq;
        onId?.(id);
        if (method === "session/prompt") {
          prompts.push(params.prompt);
          queueMicrotask(async () => {
            try {
              if (onPrompt) {
                await onPrompt(driver, params.prompt);
              } else {
                driver.agyNotification("session/update", {
                  update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Hello from agy" } },
                });
              }
              callbacks?.result?.({ stopReason: "end_turn" });
            } catch (error) {
              callbacks?.error?.(error);
            }
          });
        }
        return Promise.resolve({});
      },
      notify() {},
    };
    driver.emit(driver.mapper.started({ sessionId: "agy-sess-1", model: "gemini-4-hydrogen", cwd: scratch }));
  };

  await driver.handle({
    type: "start",
    config: {
      cwd: scratch,
      model: "gemini-4-hydrogen",
      persistSession,
      appendSystemPrompt: "Owner instructions.",
      ...(toolsConfig !== undefined ? { tools: toolsConfig } : {}),
    },
  });

  return {
    driver,
    frames,
    prompts,
    subagents,
    openedAppend: () => openedAppend,
    events: (type) => frames.filter((f) => f.type === "event" && f.event?.type === type).map((f) => f.event),
    async waitDone(count) {
      for (let i = 0; i < 50; i++) {
        if (frames.filter((f) => f.type === "event" && f.event?.type === "done").length >= count) return;
        await new Promise((r) => setImmediate(r));
      }
      throw new Error(`done #${count} did not arrive; events: ${JSON.stringify(frames.map((f) => f.event?.type))}`);
    },
  };
}

test("subagent commands, sidecar persistence across restart, prompt blocks, and mid-session <system-reminder> notes", async () => {
  const sidecar = join(scratch, "sidecar-subagents.jsonl");
  const agentsDir = join(scratch, "agents");
  mkdirSync(agentsDir, { recursive: true });
  writeFileSync(join(agentsDir, "planner.md"), "---\nname: planner\ndescription: Plans changes\n---\nPlan carefully.\n");

  const run1 = await createInProcessDriver({
    sidecarFile: sidecar,
    agentDirs: () => [agentsDir],
    contextFiles: [{ path: join(scratch, "AGENTS.md"), content: "Follow conventions." }],
  });

  // Initial addendum includes file_references, chatRendering, owner prompt, delegation guard, and project_context.
  const append1 = run1.openedAppend();
  assert.ok(append1.includes(FILE_REFERENCES), "file_references present");
  assert.ok(append1.includes("<chat_rendering>Render cleanly.</chat_rendering>"), "chatRendering present");
  assert.ok(append1.includes("Owner instructions."), "owner prompt present");
  assert.ok(append1.includes("Subagent Usage Policy"), "delegation guard present by default");
  assert.ok(append1.includes("Follow conventions."), "project context present");

  // /orchestrate status is handled by driver without calling agy.
  await run1.driver.handle({ type: "send", text: "/orchestrate status" });
  assert.equal(run1.prompts.length, 0);
  assert.match(run1.events("textDelta").at(-1).text, /off/i);

  // /subagents lists the profile without calling agy.
  await run1.driver.handle({ type: "send", text: "/subagents" });
  assert.equal(run1.prompts.length, 0);
  assert.match(run1.events("textDelta").at(-1).text, /planner/);

  // /subagent-status and /subagent-retry handled without calling agy.
  await run1.driver.handle({ type: "send", text: "/subagent-status" });
  assert.equal(run1.prompts.length, 0);
  await run1.driver.handle({ type: "send", text: "/subagent-retry" });
  assert.equal(run1.prompts.length, 0);

  // /orchestrate on writes to sidecar; next prompt carries <system-reminder> once!
  await run1.driver.handle({ type: "send", text: "/orchestrate on" });
  assert.equal(run1.prompts.length, 0);
  assert.ok(existsSync(sidecar), "sidecar file persisted on disk");

  await run1.driver.handle({ type: "send", text: "Build the feature" });
  await run1.waitDone(6);
  assert.equal(run1.prompts.length, 1);
  const firstPromptText = run1.prompts[0].map((p) => p.text).join("");
  assert.match(firstPromptText, /<system-reminder>/);
  assert.match(firstPromptText, /orchestrate on/);
  assert.match(firstPromptText, /Build the feature/);

  // Second prompt does NOT repeat the reminder (tracked by DELEGATION_GIVEN_ENTRY).
  await run1.driver.handle({ type: "send", text: "Second message" });
  await run1.waitDone(7);
  const secondPromptText = run1.prompts[1].map((p) => p.text).join("");
  assert.ok(!secondPromptText.includes("<system-reminder>"), `unexpected repeat reminder: ${secondPromptText}`);

  await run1.driver.close();

  // Restarted driver reads sidecar and starts with orchestrator prompt already in addendum!
  const run2 = await createInProcessDriver({ sidecarFile: sidecar, agentDirs: () => [agentsDir] });
  assert.ok(run2.openedAppend().includes(ORCHESTRATOR_PROMPT_MARKER), "orchestrator prompt restored from sidecar");
  await run2.driver.close();
});

test("/explain, /scripts, and codemode tool work with sidecar persistence and mcp_cypher_codemode reminders", async () => {
  const sidecar = join(scratch, "sidecar-modes.jsonl");
  const run = await createInProcessDriver({ sidecarFile: sidecar });

  // /explain status -> off
  await run.driver.handle({ type: "send", text: "/explain status" });
  assert.equal(run.prompts.length, 0);
  assert.match(run.events("textDelta").at(-1).text, /Explainer is off/);

  // /explain auth -> sends firstPrompt to agy + <system-reminder> tracking block
  await run.driver.handle({ type: "send", text: "/explain auth" });
  await run.waitDone(2);
  assert.equal(run.prompts.length, 1);
  const explainPrompt = run.prompts[0].map((p) => p.text).join("");
  assert.match(explainPrompt, /<cypher_explain>focus=auth<\/cypher_explain>/);
  assert.match(explainPrompt, /Write the explainer focusing on: auth/);

  // /explain off -> stops explainer without calling agy
  await run.driver.handle({ type: "send", text: "/explain off" });
  assert.equal(run.prompts.length, 1);
  assert.match(run.events("textDelta").at(-1).text, /Explainer turned off/);

  // /scripts off -> disables codemode tool and tells model mcp_cypher_codemode is off
  const listed = await run.driver.socketRequest({ type: "tools/list" });
  assert.ok(listed.tools.some((t) => t.name === CODEMODE_TOOL), "codemode registered");

  await run.driver.handle({ type: "send", text: "/scripts off" });
  assert.match(run.events("textDelta").at(-1).text, /Scripts off/);

  // Calling codemode while off is refused.
  assert.deepEqual(
    await run.driver.hook({
      hookEventName: "PreToolUse",
      conversationId: "agy-sess-1",
      toolCall: { id: "cm1", name: "mcp_cypher_codemode", args: { code: 'call:echo:{"text":"hi"}' } },
    }),
    { decision: "auto_approve" },
  );
  const offRes = await run.driver.socketRequest({
    type: "tools/call",
    name: "codemode",
    arguments: { code: 'call:echo:{"text":"hi"}' },
  });
  assert.equal(offRes.result.isError, true);

  // Next prompt carries <system-reminder> naming mcp_cypher_codemode (not mcp__cypher__codemode!).
  await run.driver.handle({ type: "send", text: "Continue" });
  await run.waitDone(5);
  const afterOff = run.prompts[1].map((p) => p.text).join("");
  assert.match(afterOff, /mcp_cypher_codemode/);
  assert.ok(!afterOff.includes("mcp__cypher__codemode"), afterOff);

  // /scripts on -> codemode runs nested Cypher tools again.
  await run.driver.handle({ type: "send", text: "/scripts on" });
  const scriptCode = 'const r = await tools.echo({ text: "ok" }); text(r);';
  assert.deepEqual(
    await run.driver.hook({
      hookEventName: "PreToolUse",
      conversationId: "agy-sess-1",
      toolCall: { id: "cm2", name: "mcp_cypher_codemode", args: { code: scriptCode } },
    }),
    { decision: "auto_approve" },
  );
  const onRes = await run.driver.socketRequest({
    type: "tools/call",
    name: "codemode",
    arguments: { code: scriptCode },
  });
  assert.equal(onRes.result.isError, undefined, JSON.stringify(onRes));
  const combinedText = onRes.result.content.map((part) => part.text ?? "").join("\n");
  assert.match(combinedText, /echo:ok/);

  await run.driver.close();

  // Locked profile without codemode refuses /scripts on.
  const locked = await createInProcessDriver({ toolsConfig: ["read", "bash"] });
  await locked.driver.handle({ type: "send", text: "/scripts on" });
  assert.match(locked.events("textDelta").at(-1).text, /Scripts are not available/);
  await locked.driver.close();
});

test("one-shot run (persistSession: false) never writes sidecar file", async () => {
  const sidecar = join(scratch, "should-not-exist.jsonl");
  const run = await createInProcessDriver({ sidecarFile: sidecar, persistSession: false, toolsConfig: [] });
  await run.driver.handle({ type: "send", text: "Title this chat" });
  await run.waitDone(1);
  assert.equal(existsSync(sidecar), false);
  await run.driver.close();
});

test("ChatTranslation translates input before agy and settles final reply translation before Done", async () => {
  const sidecar = join(scratch, "sidecar-translation.jsonl");
  const dictionary = {
    "你好，请检查一下": "Hello in English",
    "Here is the final English answer.": "来自 agy 的回复",
  };
  const fakeModels = {
    find(provider, id) {
      return { provider, id, api: "fake", reasoning: false };
    },
    stream(_model, request) {
      const raw = request.messages.map((m) => m.content).join("\n");
      const source = translationPayload(raw);
      const text = `<translation>\n${dictionary[source] ?? source}\n</translation>`;
      const content = [{ type: "text", text }];
      return {
        async *[Symbol.asyncIterator]() {
          yield { type: "text_delta", partial: { content } };
        },
        async result() {
          return { stopReason: "stop", content };
        },
      };
    },
  };
  const fakeSettings = () => ({
    sourceLanguage: "auto",
    targetLanguage: "English",
    translationModel: `${ANTIGRAVITY_PROVIDER}/gemini-4-hydrogen`,
    enabledModels: [`${ANTIGRAVITY_PROVIDER}/gemini-4-hydrogen`],
    outputMode: "append",
    translateUserMessages: true,
    translateFinalResponses: true,
    translateIntermediateResponses: true,
  });

  const run = await createInProcessDriver({
    sidecarFile: sidecar,
    translation: (self) =>
      new ChatTranslation(
        {
          provider: ANTIGRAVITY_PROVIDER,
          model: () => self.config?.model ?? undefined,
          sessionId: () => self.mapper?.sessionId ?? "agy-sess-1",
          event: (event) => self.deps.write({ type: "event", event }),
          appendEntry: (type, data) => self.chatHost.appendEntry(type, data),
          models: fakeModels,
        },
        fakeSettings,
      ),
    onPrompt: async (drv) => {
      drv.agyNotification("session/update", {
        update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Here is the final English answer." } },
      });
    },
  });

  await run.driver.handle({ type: "send", text: "你好，请检查一下" });
  await run.waitDone(1);

  // Input was translated before reaching agy.
  const sentText = run.prompts[0].map((p) => p.text).join("");
  assert.match(sentText, /Hello in English/);

  // Translation frame landed BEFORE the done frame!
  const eventTypes = run.frames.filter((f) => f.type === "event").map((f) => f.event.type);
  const trIdx = eventTypes.lastIndexOf("translation");
  const doneIdx = eventTypes.lastIndexOf("done");
  assert.ok(trIdx >= 0 && trIdx < doneIdx, `expected translation before done, got: ${JSON.stringify(eventTypes)}`);
  assert.equal(run.events("translation").at(-1).text, "Here is the final English answer.\n\n---\n\n来自 agy 的回复");

  await run.driver.close();
});

test("codemodeTools (read/ls/grep/find): exposed inside codemode scripts only, absent from top-level tools/list, deduplicated, and strictly filtered by locked config.tools", async () => {
  const makeExtra = () => [
    {
      name: "read",
      label: "Read",
      description: "Read a file",
      parameters: { type: "object", properties: { path: { type: "string" } }, required: ["path"] },
      async handler(args) {
        if (String(args.path).includes(".env")) return { content: [{ type: "text", text: "Permission denied: sensitive file" }], isError: true };
        return { content: [{ type: "text", text: `read:${args.path}` }] };
      },
    },
    {
      name: "ls",
      label: "Ls",
      description: "List a directory",
      parameters: { type: "object", properties: { path: { type: "string" } } },
      async handler(args) {
        return { content: [{ type: "text", text: `ls:${args.path ?? "."}` }] };
      },
    },
    {
      name: "grep",
      label: "Grep",
      description: "Search contents",
      parameters: { type: "object", properties: { pattern: { type: "string" } }, required: ["pattern"] },
      async handler(args) {
        return { content: [{ type: "text", text: `grep:${args.pattern}` }] };
      },
    },
    {
      name: "find",
      label: "Find",
      description: "Find files",
      parameters: { type: "object", properties: { pattern: { type: "string" } }, required: ["pattern"] },
      async handler(args) {
        return { content: [{ type: "text", text: `find:${args.pattern}` }] };
      },
    },
    // Duplicate of a top-level tool (`echo`): must not be listed twice in codemode.
    {
      name: "echo",
      label: "Echo dup",
      description: "Duplicate echo",
      parameters: { type: "object" },
      async handler() {
        return { content: [{ type: "text", text: "dup" }] };
      },
    },
  ];

  // 1. Unlocked chat: read/ls/grep/find appear inside codemode description & scripts, NEVER in top-level tools/list or direct tools/call.
  const unlocked = await createInProcessDriver({ codemodeTools: makeExtra });
  const listed = (await unlocked.driver.socketRequest({ type: "tools/list" })).tools;
  const topNames = listed.map((tool) => tool.name);
  assert.ok(topNames.includes(CODEMODE_TOOL), topNames.join(","));
  for (const name of ["read", "ls", "grep", "find"]) {
    assert.ok(!topNames.includes(name), `${name} must not be exposed at top level: ${topNames.join(",")}`);
  }
  const cmDesc = listed.find((tool) => tool.name === CODEMODE_TOOL).description;
  for (const name of ["read", "ls", "grep", "find", "echo"]) {
    assert.ok(cmDesc.includes(`### \`${name}\``), `${name} documented inside codemode`);
  }
  assert.equal(cmDesc.split("### `echo`").length - 1, 1, "duplicate echo deduplicated");

  // Direct MCP call to `read` is refused as unknown even if attempted.
  const directRead = await unlocked.driver.socketRequest({ type: "tools/call", name: "read", arguments: { path: "a.txt" } });
  assert.equal(directRead.result.isError, true);
  assert.match(directRead.result.content[0].text, /Unknown tool read/);

  // Calling read/ls/grep/find inside a codemode script succeeds; handler-level permission denial propagates as error.
  const runScript = async (driver, id, code) => {
    assert.deepEqual(
      await driver.hook({ hookEventName: "PreToolUse", conversationId: "agy-sess-1", toolCall: { id, name: "mcp_cypher_codemode", args: { code } } }),
      { decision: "auto_approve" },
    );
    return driver.socketRequest({ type: "tools/call", name: "codemode", arguments: { code } });
  };

  const okScript = await runScript(
    unlocked.driver,
    "cm-extra-1",
    'const res = await Promise.all([tools.read({ path: "a.ts" }), tools.ls({ path: "src" }), tools.grep({ pattern: "foo" }), tools.find({ pattern: "*.ts" }), tools.echo({ text: "hi" })]); return res.join("|");',
  );
  assert.equal(okScript.result.isError, undefined, JSON.stringify(okScript));
  assert.match(okScript.result.content.map((p) => p.text ?? "").join("\n"), /read:a\.ts\|ls:src\|grep:foo\|find:\*\.ts\|echo:hi/);

  const deniedScript = await runScript(unlocked.driver, "cm-extra-2", 'return await tools.read({ path: ".env" });');
  assert.equal(deniedScript.result.isError, true);
  assert.match(deniedScript.result.content.map((p) => p.text ?? "").join("\n"), /Permission denied: sensitive file/);
  await unlocked.driver.close();

  // 2. Partially locked profile (`["codemode", "read", "grep"]`): only `read` and `grep` enter codemode; `ls`/`find`/`echo` are excluded.
  const partial = await createInProcessDriver({ codemodeTools: makeExtra, toolsConfig: ["codemode", "read", "grep"] });
  const partialList = (await partial.driver.socketRequest({ type: "tools/list" })).tools;
  assert.deepEqual(partialList.map((tool) => tool.name), [CODEMODE_TOOL]);
  const partialDesc = partialList[0].description;
  assert.ok(partialDesc.includes("### `read`") && partialDesc.includes("### `grep`"), partialDesc);
  for (const excluded of ["ls", "find", "echo"]) {
    assert.ok(!partialDesc.includes(`### \`${excluded}\``), `${excluded} must be filtered out: ${partialDesc}`);
  }
  const partialScript = await runScript(
    partial.driver,
    "cm-partial-1",
    'return JSON.stringify({ r: await tools.read({ path: "x" }), g: await tools.grep({ pattern: "y" }), hasLs: typeof tools.ls, hasFind: typeof tools.find });',
  );
  assert.equal(partialScript.result.isError, undefined, JSON.stringify(partialScript));
  assert.match(partialScript.result.content.map((p) => p.text ?? "").join("\n"), /"r":"read:x","g":"grep:y","hasLs":"undefined","hasFind":"undefined"/);
  // Defense in depth: policy.decide rejects `mcp_cypher_ls` under the locked `only` list while allowing `mcp_cypher_read`.
  assert.equal((await partial.driver.policy.decide("mcp_cypher_ls", {}, partial.driver.policy.request(undefined, "d1"))).ok, false);
  assert.equal((await partial.driver.policy.decide("mcp_cypher_read", {}, partial.driver.policy.request(undefined, "d2"))).ok, true);
  await partial.driver.close();

  // 3. Locked profile with `codemode` only (all extra tools omitted).
  const cmOnly = await createInProcessDriver({ codemodeTools: makeExtra, toolsConfig: ["codemode"] });
  const cmOnlyList = (await cmOnly.driver.socketRequest({ type: "tools/list" })).tools;
  assert.deepEqual(cmOnlyList.map((tool) => tool.name), [CODEMODE_TOOL]);
  for (const excluded of ["read", "ls", "grep", "find", "echo"]) {
    assert.ok(!cmOnlyList[0].description.includes(`### \`${excluded}\``), `${excluded} must be omitted`);
  }
  await cmOnly.driver.close();

  // 4. Locked profile without `codemode`: `codemodeTools` is never called and nothing leaks to tools/list.
  let extraCalled = false;
  const noCm = await createInProcessDriver({
    codemodeTools: () => {
      extraCalled = true;
      return makeExtra();
    },
    toolsConfig: ["read", "ls", "grep", "find"],
  });
  assert.equal(extraCalled, false);
  assert.deepEqual((await noCm.driver.socketRequest({ type: "tools/list" })).tools.map((t) => t.name), []);
  await noCm.driver.close();
});
