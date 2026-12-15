// Lazy MCP calls (`call_mcp_tool`) through the agy driver's PreToolUse hook and MCP bridge gate
// (`Driver.hook` + `Driver.socketRequest({ type: "tools/call" })`), in-process with no Unix
// domain sockets so it runs inside restricted sandboxes too.
import assert from "node:assert/strict";
import { test } from "node:test";

import { Driver } from "./driver.ts";
import { AgyMapper } from "./mapper.ts";
import { AgyPolicy } from "./policy-host.ts";
import { agyResolvedCall } from "./tool-kinds.ts";

function makeDriver({ only, servers = [], ownerAllows = false, tools } = {}) {
  const frames = [];
  const logs = [];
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
        call.progress?.({ content: [{ type: "text", text: `running:${args.command}` }] });
        return { content: [{ type: "text", text: `ran(${call.toolUseId}):${JSON.stringify(args)}` }] };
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
  driver.policy = new AgyPolicy({
    cwd: process.cwd(),
    permissions: () => ({
      status: { available: true },
      audit: { write() {} },
      async requestToolUse() {
        return ownerAllows ? { ok: true } : { ok: false, reason: "Permission denied by the owner." };
      },
      async gateTool() {
        return undefined;
      },
    }),
    ask: async () => undefined,
    notify() {},
    branch: () => [],
    servers,
    ...(only ? { only } : {}),
    cypherTools: () => offered.map((tool) => tool.name),
  });
  driver.mapper = new AgyMapper({ mint: () => "msg-1", servers });
  return { driver, frames, logs };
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
