// Lazy MCP calls (`call_mcp_tool`) through the agy driver's PreToolUse hook and MCP bridge gate
// (`Driver.hook` + `Driver.socketRequest({ type: "tools/call" })`), in-process with no Unix
// domain sockets so it runs inside restricted sandboxes too.
import assert from "node:assert/strict";
import { test } from "node:test";

import { AGY_ALWAYS_LOAD_META, Driver, isEagerCypherTool } from "./driver.ts";
import { AgyMapper } from "./mapper.ts";
import { AgyPolicy } from "./policy-host.ts";
import { agyResolvedCall } from "./tool-kinds.ts";

function makeDriver({ only, servers = [], ownerAllows = false, ownerAbort = false, enforcing = true, floorOnly = false, tools } = {}) {
  const frames = [];
  const logs = [];
  let aborted = 0;
  let askCount = 0;
  let bashDecisions = 0;
  const driver = new Driver({
    write: (frame) => frames.push(frame),
    permissions: () => ({ status: { available: true } }),
    node: process.execPath,
    hookBridge: "/dev/null",
    mcpBridge: "/dev/null",
    log: (line) => logs.push(line),
  });
  driver.config = { cwd: process.cwd() };
  driver.ownerServers = servers;
  driver.sessions.add("sess-1");
  const offered = tools ?? [
    {
      name: "list_projects",
      description: "List projects",
      parameters: { type: "object" },
      async handler(_args, call) {
        return { content: [{ type: "text", text: `projects(${call.toolUseId})` }] };
      },
    },
    {
      name: "bash",
      description: "Run bash",
      parameters: { type: "object" },
      async handler(args, call) {
        const pre = call.chat?.predecided?.(call.toolUseId);
        call.progress?.({ content: [{ type: "text", text: `running:${args.command}` }] });
        return {
          content: [{ type: "text", text: `ran(${call.toolUseId}):${JSON.stringify(args)}` }],
          details: pre?.kind === "bash" && pre.decision.ok && pre.decision.outside ? { cypherPermissions: pre.decision.outside.record } : undefined,
        };
      },
    },
    {
      name: "request_permission",
      description: "Request permission",
      parameters: { type: "object" },
      async handler(_args, call) {
        const pre = call.chat?.predecided?.(call.toolUseId);
        if (pre?.kind === "request_permission") {
          return {
            content: [{ type: "text", text: pre.outcome.text }],
            details: pre.outcome.record ? { cypherPermissions: pre.outcome.record } : undefined,
          };
        }
        return { content: [{ type: "text", text: "unexpected-unpredecided" }], isError: true };
      },
    },
    {
      name: "goal_complete",
      description: "Complete goal",
      parameters: { type: "object" },
      async handler() {
        return { content: [{ type: "text", text: "goal-done" }] };
      },
    },
  ];
  driver.tools = offered;
  const stubPermissions = {
    status: { available: true },
    enforcing,
    floorOnly,
    projectName: "test-project",
    audit: { write() {} },
    setTurn() {},
    async syncLevel() {},
    checkCommand(command) {
      bashDecisions++;
      if (/^deny-me/.test(command)) return { kind: "deny", reason: "Permission denied: rule blocks deny-me." };
      return { kind: "sandbox" };
    },
    async gateLine() {
      return undefined;
    },
    async fullAccessCommand(command, _cwd, host) {
      if (!/floor-hit/.test(command)) return { ok: true };
      const picked = await host.ui.select("Run this command?", ["Run once", "Deny", "Deny and stop"]);
      if (picked === "Run once") return { ok: true };
      if (picked === "Deny and stop") return { ok: false, reason: "The user denied this and stopped the turn.", abort: true };
      return { ok: false, reason: "Permission denied by the owner." };
    },
    async requestEscalation(command, _proposal, host) {
      const picked = await host.ui.select(`Run ${command}?`, ["Allow once", "Deny", "Deny and stop"]);
      if (picked === "Allow once") return { ok: true, scope: "once", by: "user" };
      if (picked === "Deny and stop") return { ok: false, reason: "The user denied this and stopped the turn.", abort: true };
      return { ok: false, reason: "The user denied running this outside the sandbox." };
    },
    async requestPermission(input, host) {
      const picked = await host.ui.select(`Allow ${input.capability} on ${input.paths?.join(", ")}?`, ["Allow once", "Deny", "Deny and stop"]);
      if (picked === "Allow once") return { ok: true, text: `Approved (once) for ${input.paths?.join(", ")}`, record: { outcome: "allowed", scope: "once" } };
      if (picked === "Deny and stop") return { ok: false, text: "The user denied this and stopped the turn.", abort: true };
      return { ok: false, text: "Permission denied by the owner." };
    },
    async requestToolUse() {
      return ownerAllows ? { ok: true } : { ok: false, reason: "Permission denied by the owner." };
    },
    async gateTool() {
      return undefined;
    },
  };
  driver.policy = new AgyPolicy({
    cwd: process.cwd(),
    permissions: () => stubPermissions,
    ask: async () => {
      askCount++;
      if (ownerAbort) return ["Deny and stop"];
      return ownerAllows ? ["Allow once"] : ["Deny"];
    },
    abort: () => {
      aborted++;
    },
    notify() {},
    branch: () => [],
    servers,
    ...(only ? { only } : {}),
    cypherTools: () => offered.map((tool) => tool.name),
  });
  driver.mapper = new AgyMapper({ mint: () => "msg-1", servers });
  return {
    driver,
    frames,
    logs,
    aborted: () => aborted,
    askCount: () => askCount,
    bashDecisions: () => bashDecisions,
  };
}

const preToolUse = (id, name, args) => ({
  hookEventName: "PreToolUse",
  conversationId: "sess-1",
  toolCall: { id, name, args },
});

test("agyResolvedCall unwraps lazy MCP calls for cypher and configured servers and drops toolSummary", () => {
  assert.deepEqual(
    agyResolvedCall("call_mcp_tool", { ServerName: "cypher", ToolName: "bash", Arguments: { command: "ls", toolSummary: "Inner" }, toolSummary: "Outer" }, []),
    ["mcp_cypher_bash", { command: "ls" }],
  );
  assert.deepEqual(
    agyResolvedCall("call_mcp_tool", { ServerName: "cypher", ToolName: "bash", Arguments: '{"command":"ls","toolSummary":"Inner"}' }, []),
    ["mcp_cypher_bash", { command: "ls" }],
  );
  assert.deepEqual(
    agyResolvedCall("call_mcp_tool", { ServerName: "cypher", ToolName: "list_projects" }, []),
    ["mcp_cypher_list_projects", {}],
  );
  assert.deepEqual(
    agyResolvedCall("call_mcp_tool", { ServerName: "github", ToolName: "list_issues", Arguments: { state: "open" } }, ["github"]),
    ["mcp_github_list_issues", { state: "open" }],
  );
  assert.deepEqual(
    agyResolvedCall("call_mcp_tool", { ServerName: "unknown", ToolName: "drop", Arguments: {}, toolSummary: "x" }, ["github"]),
    ["call_mcp_tool", { ServerName: "unknown", ToolName: "drop", Arguments: {} }],
  );
  assert.deepEqual(
    agyResolvedCall("mcp_cypher_bash", { command: "pwd", toolSummary: "Print cwd" }, []),
    ["mcp_cypher_bash", { command: "pwd" }],
  );
});

test("lazy call_mcp_tool for Cypher tools (empty, omitted, null, object, JSON-string args, and toolSummary) passes hook and executes via tools/call", async () => {
  const { driver, frames, logs } = makeDriver();

  // 1. Empty Arguments ({}) — workspace list_projects
  assert.deepEqual(await driver.hook(preToolUse("c1", "call_mcp_tool", { ServerName: "cypher", ToolName: "list_projects", Arguments: {} })), { decision: "auto_approve" });
  const r1 = await driver.socketRequest({ type: "tools/call", name: "list_projects", arguments: {} });
  assert.equal(r1.result.isError, undefined);
  assert.equal(r1.result.content[0].text, "projects(c1)");

  // 2. Omitted Arguments
  assert.deepEqual(await driver.hook(preToolUse("c2", "call_mcp_tool", { ServerName: "cypher", ToolName: "list_projects" })), { decision: "auto_approve" });
  const r2 = await driver.socketRequest({ type: "tools/call", name: "list_projects", arguments: {} });
  assert.equal(r2.result.isError, undefined);
  assert.equal(r2.result.content[0].text, "projects(c2)");

  // 3. Null Arguments
  assert.deepEqual(await driver.hook(preToolUse("c3", "call_mcp_tool", { ServerName: "cypher", ToolName: "list_projects", Arguments: null })), { decision: "auto_approve" });
  const r3 = await driver.socketRequest({ type: "tools/call", name: "list_projects", arguments: {} });
  assert.equal(r3.result.isError, undefined);
  assert.equal(r3.result.content[0].text, "projects(c3)");

  // 4. Object Arguments with inner + outer toolSummary and nested keys in a different order
  assert.deepEqual(
    await driver.hook(
      preToolUse("c4", "call_mcp_tool", {
        ServerName: "cypher",
        ToolName: "bash",
        Arguments: { timeout: 30, command: "git diff", toolSummary: "Inner label" },
        toolSummary: "Outer label",
      }),
    ),
    { decision: "auto_approve" },
  );
  const r4 = await driver.socketRequest({
    type: "tools/call",
    name: "bash",
    arguments: { command: "git diff", timeout: 30, toolSummary: "Bridge label" },
  });
  assert.equal(r4.result.isError, undefined);
  assert.equal(r4.result.content[0].text, 'ran(c4):{"command":"git diff","timeout":30}');
  assert.ok(frames.some((frame) => frame.event?.type === "toolProgress" && frame.event.id === "c4" && frame.event.output === "running:git diff"));

  // 5. JSON-string Arguments
  assert.deepEqual(
    await driver.hook(
      preToolUse("c5", "call_mcp_tool", {
        ServerName: "cypher",
        ToolName: "bash",
        Arguments: '{"timeout":15,"command":"echo ok"}',
      }),
    ),
    { decision: "auto_approve" },
  );
  const r5 = await driver.socketRequest({ type: "tools/call", name: "bash", arguments: { command: "echo ok", timeout: 15 } });
  assert.equal(r5.result.isError, undefined);
  assert.equal(r5.result.content[0].text, 'ran(c5):{"command":"echo ok","timeout":15}');

  // Logs name both the wrapper and the resolved tool.
  assert.ok(logs.some((line) => line.includes("policy: hook c1 call_mcp_tool (mcp_cypher_list_projects) → auto_approve")), logs.join("\n"));
});

test("fail closed: replay, argument mismatch, profile-denied call, and non-cypher servers are refused by tools/call", async () => {
  const { driver } = makeDriver({ only: ["read", "bash"], servers: ["github"], ownerAllows: true });

  // Single-use: a second tools/call for one hook approval is refused.
  assert.deepEqual(await driver.hook(preToolUse("c1", "call_mcp_tool", { ServerName: "cypher", ToolName: "bash", Arguments: { command: "ls" } })), { decision: "auto_approve" });
  const first = await driver.socketRequest({ type: "tools/call", name: "bash", arguments: { command: "ls" } });
  assert.equal(first.result.isError, undefined);
  const replay = await driver.socketRequest({ type: "tools/call", name: "bash", arguments: { command: "ls" } });
  assert.equal(replay.result.isError, true);
  assert.match(replay.result.content[0].text, /not checked by Cypher's permission policy/);

  // Argument tampering: different command than what the hook approved is refused.
  assert.deepEqual(await driver.hook(preToolUse("c2", "call_mcp_tool", { ServerName: "cypher", ToolName: "bash", Arguments: { command: "ls" } })), { decision: "auto_approve" });
  const tampered = await driver.socketRequest({ type: "tools/call", name: "bash", arguments: { command: "rm -rf /" } });
  assert.equal(tampered.result.isError, true);
  assert.match(tampered.result.content[0].text, /not checked by Cypher's permission policy/);

  // Profile-denied Cypher tool: hook denies it AND tools/call refuses it even though driver.tools still lists it.
  const denied = await driver.hook(preToolUse("c3", "call_mcp_tool", { ServerName: "cypher", ToolName: "goal_complete", Arguments: {} }));
  assert.equal(denied.decision, "deny");
  const afterDeny = await driver.socketRequest({ type: "tools/call", name: "goal_complete", arguments: {} });
  assert.equal(afterDeny.result.isError, true);
  assert.match(afterDeny.result.content[0].text, /not checked by Cypher's permission policy/);

  // Non-cypher server (even when owner approves) never authorizes a Cypher tool of the same name.
  const otherServer = await driver.hook(preToolUse("c4", "call_mcp_tool", { ServerName: "elsewhere", ToolName: "bash", Arguments: { command: "pwd" } }));
  assert.equal(otherServer.decision, "auto_approve");
  const crossServer = await driver.socketRequest({ type: "tools/call", name: "bash", arguments: { command: "pwd" } });
  assert.equal(crossServer.result.isError, true);
  assert.match(crossServer.result.content[0].text, /not checked by Cypher's permission policy/);
});

test("mcp_cypher_bash and mcp_cypher_request_permission ask the owner inside PreToolUse (24h budget) and hand predecided result once to tools/call", async () => {
  // 1. Escalated bash approved by owner inside PreToolUse (lazy call_mcp_tool form):
  const allowed = makeDriver({ ownerAllows: true });
  const hookRes = await allowed.driver.hook(
    preToolUse("b1", "call_mcp_tool", {
      ServerName: "cypher",
      ToolName: "bash",
      Arguments: { command: "git push origin feature", escalate: { label: "Push branch", reason: "needs ssh" } },
    }),
  );
  assert.deepEqual(hookRes, { decision: "auto_approve" });
  assert.equal(allowed.askCount(), 1, "owner asked inside PreToolUse");
  assert.equal(allowed.bashDecisions(), 1);
  assert.equal(allowed.driver.policy.permissionOf("b1")?.outcome, "outside");
  // Handler consumes predecided once without asking again:
  const callRes = await allowed.driver.socketRequest({
    type: "tools/call",
    name: "bash",
    arguments: { command: "git push origin feature", escalate: { label: "Push branch", reason: "needs ssh" } },
  });
  assert.equal(callRes.result.isError, undefined);
  assert.equal(allowed.askCount(), 1, "not asked a second time in tools/call");
  assert.equal(allowed.driver.policy.takePredecided("b1"), undefined, "predecided consumed once");

  // 2. Escalated bash denied by owner inside PreToolUse (eager mcp_cypher_bash form):
  const denied = makeDriver({ ownerAllows: false });
  const denyRes = await denied.driver.hook(
    preToolUse("b2", "mcp_cypher_bash", { command: "git push", escalate: { label: "Push", reason: "ssh" } }),
  );
  assert.equal(denyRes.decision, "deny");
  assert.match(denyRes.reason, /denied running this outside the sandbox/);
  assert.equal(denied.askCount(), 1);
  assert.equal(denied.driver.policy.takePredecided("b2"), undefined);
  // tools/call refuses because hook denied:
  const blocked = await denied.driver.socketRequest({ type: "tools/call", name: "bash", arguments: { command: "git push", escalate: { label: "Push", reason: "ssh" } } });
  assert.equal(blocked.result.isError, true);

  // 3. "Deny and stop" aborts the turn from PreToolUse:
  const stopped = makeDriver({ ownerAbort: true });
  const stopRes = await stopped.driver.hook(
    preToolUse("b3", "mcp_cypher_bash", { command: "rm -rf /tmp/x", escalate: { label: "Clean", reason: "cleanup" } }),
  );
  assert.equal(stopRes.decision, "deny");
  assert.equal(stopped.aborted(), 1, "Deny and stop invokes abort()");

  // 4. mcp_cypher_request_permission asks inside PreToolUse and hands predecided outcome to tools/call:
  const perm = makeDriver({ ownerAllows: true });
  const permHook = await perm.driver.hook(
    preToolUse("p1", "call_mcp_tool", {
      ServerName: "cypher",
      ToolName: "request_permission",
      Arguments: { capability: "read", paths: ["/tmp/.env"], reason: "inspect config" },
    }),
  );
  assert.deepEqual(permHook, { decision: "auto_approve" });
  assert.equal(perm.askCount(), 1);
  const permCall = await perm.driver.socketRequest({
    type: "tools/call",
    name: "request_permission",
    arguments: { capability: "read", paths: ["/tmp/.env"], reason: "inspect config" },
  });
  assert.equal(permCall.result.isError, undefined);
  assert.match(permCall.result.content[0].text, /Approved \(once\) for \/tmp\/\.env/);
  assert.equal(perm.askCount(), 1);

  // 5. mcp_cypher_request_permission Deny and stop aborts the turn:
  const permStop = makeDriver({ ownerAbort: true });
  const permStopRes = await permStop.driver.hook(
    preToolUse("p2", "mcp_cypher_request_permission", { capability: "write", paths: ["/tmp/.env"], reason: "edit" }),
  );
  assert.equal(permStopRes.decision, "deny");
  assert.equal(permStop.aborted(), 1);
});

test("1.5.26+ tiered MCP eager/lazy: core Cypher tools carry _meta['antigravity/alwaysLoad']: true while low-frequency workspace/history tools omit it", async () => {
  const { driver } = makeDriver({
    tools: [
      { name: "bash", description: "Run shell", parameters: { type: "object" }, async handler() { return { content: [] }; } },
      { name: "request_permission", description: "Ask permission", parameters: { type: "object" }, async handler() { return { content: [] }; } },
      { name: "codemode", description: "Run script", parameters: { type: "object" }, async handler() { return { content: [] }; } },
      { name: "subagent", description: "Delegate", parameters: { type: "object" }, async handler() { return { content: [] }; } },
      { name: "memory", description: "Memory", parameters: { type: "object" }, async handler() { return { content: [] }; } },
      { name: "goal_complete", description: "Finish goal", parameters: { type: "object" }, async handler() { return { content: [] }; } },
      { name: "desktop_act", description: "Desktop action", parameters: { type: "object" }, async handler() { return { content: [] }; } },
      { name: "list_projects", description: "List workspace projects", parameters: { type: "object" }, async handler() { return { content: [] }; } },
      { name: "save_routine", description: "Save routine", parameters: { type: "object" }, async handler() { return { content: [] }; } },
      { name: "search_history", description: "Search history", parameters: { type: "object" }, async handler() { return { content: [] }; } },
      { name: "read_history", description: "Read history", parameters: { type: "object" }, async handler() { return { content: [] }; } },
    ],
  });

  const listed = (await driver.socketRequest({ type: "tools/list" })).tools;
  const byName = Object.fromEntries(listed.map((tool) => [tool.name, tool]));

  for (const eager of ["bash", "wait", "request_permission", "codemode", "subagent", "memory", "goal_complete", "desktop_act"]) {
    assert.equal(isEagerCypherTool(eager), true, eager);
    if (byName[eager]) assert.deepEqual(byName[eager]._meta, AGY_ALWAYS_LOAD_META, `${eager} should be eager`);
  }
  for (const lazy of ["list_projects", "save_routine", "search_history", "read_history"]) {
    assert.equal(isEagerCypherTool(lazy), false, lazy);
    assert.equal("_meta" in byName[lazy], false, `${lazy} should remain lazy`);
  }
});

test("plugin-prefixed mcp_cypher-antigravity_cypher_wait and lazy cypher-antigravity_cypher server pass PreToolUse predecided flow", async () => {
  const allowed = makeDriver({
    ownerAllows: true,
    tools: [
      {
        name: "wait",
        description: "Wait synchronously",
        parameters: { type: "object" },
        async handler(args, { toolUseId, chat }) {
          const pre = chat.predecided(toolUseId);
          return { content: [{ type: "text", text: `wait(${toolUseId}):${pre?.kind ?? "none"}:${args.label}` }] };
        },
      },
    ],
  });
  const hookRes = await allowed.driver.hook(
    preToolUse("w1", "mcp_cypher-antigravity_cypher_wait", {
      label: "PR #186 CI",
      command: "gh pr checks 186",
      escalate: { label: "Check CI", reason: "needs gh auth" },
    }),
  );
  assert.deepEqual(hookRes, { decision: "auto_approve" });
  assert.equal(allowed.askCount(), 1, "owner asked once in PreToolUse");
  assert.equal(allowed.bashDecisions(), 1);
  const callRes = await allowed.driver.socketRequest({
    type: "tools/call",
    name: "wait",
    arguments: { label: "PR #186 CI", command: "gh pr checks 186", escalate: { label: "Check CI", reason: "needs gh auth" } },
  });
  assert.equal(callRes.result.isError, undefined);
  assert.equal(callRes.result.content[0].text, "wait(w1):wait-command:PR #186 CI");

  // Lazy call_mcp_tool on plugin-namespaced cypher-antigravity_cypher server (pid mode):
  const lazyHook = await allowed.driver.hook(
    preToolUse("w2", "call_mcp_tool", {
      ServerName: "cypher-antigravity_cypher",
      ToolName: "wait",
      Arguments: { label: "bg build", pid: 4242 },
    }),
  );
  assert.deepEqual(lazyHook, { decision: "auto_approve" });
  const lazyRes = await allowed.driver.socketRequest({
    type: "tools/call",
    name: "wait",
    arguments: { label: "bg build", pid: 4242 },
  });
  assert.equal(lazyRes.result.isError, undefined);
  assert.equal(lazyRes.result.content[0].text, "wait(w2):wait-pid:bg build");
});
