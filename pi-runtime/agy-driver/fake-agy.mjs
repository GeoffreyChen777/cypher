// A fake `agy acp` for the driver's tests: ACP over stdio with the frames recorded from agy 1.5.25
// (protocol/vectors/agy-acp-v1.json) and agy's hook behaviour as the probes saw it:
// - every tool call runs the PreToolUse hook of the plugin in $FAKE_AGY_PLUGIN (`sh ./scripts/gate.sh`,
//   the plugin root as cwd, agy's env, the hook JSON on stdin, a timeout);
// - auto_approve runs the call; deny fails it with agy's prefix; force_ask asks through
//   session/request_permission; `allow` or a hook that failed, timed out or was killed (agy fails
//   OPEN) falls back to agy's default policy: reads run unasked, everything else asks.
// Prompt lines script the turn: `say <text>`, `tool <name> <json args>`, `mcp <tool> <json args>`
// (Cypher's MCP server, spawned from session/new's mcpServers), `rogue <name> <json>` (a call that
// never reaches the hook), `subtool <name> <json>` (a call inside an agy subagent), `ask`, `slow`.
// Env: FAKE_AGY_LOG (JSONL of what it saw), FAKE_AGY_SIGNED_OUT, FAKE_AGY_HANG_CANCEL,
// FAKE_AGY_HOOK_TIMEOUT_MS, FAKE_AGY_HOOK_KILL_MS (kill the hook process after N ms).
import { spawn } from "node:child_process";
import { appendFileSync, existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

const log = (entry) => {
  try {
    if (process.env.FAKE_AGY_LOG) appendFileSync(process.env.FAKE_AGY_LOG, `${JSON.stringify(entry)}\n`);
  } catch {
    // The test that started this fake has ended and removed its scratch dir.
  }
};
log({ argv: process.argv.slice(2), env: { socket: process.env.CYPHER_AGY_SOCKET ?? null, hook: process.env.CYPHER_AGY_HOOK ?? null } });

const THOUGHT_LEVELS = process.env.FAKE_AGY_THOUGHT_LEVELS
  ? process.env.FAKE_AGY_THOUGHT_LEVELS.split(",").map((s) => s.trim()).filter(Boolean)
  : ["low", "medium", "high", "xhigh"];
const AGY_VERSION = process.env.FAKE_AGY_VERSION || "1.5.25";
const DEFAULT_LEVEL = process.env.FAKE_AGY_DEFAULT_LEVEL || (THOUGHT_LEVELS.includes("high") ? "high" : THOUGHT_LEVELS[0]);
const CONFIG = (model = "gemini-4-hydrogen", level = DEFAULT_LEVEL, mode = "default") => [
  { id: "model", name: "Model", category: "model", type: "select", currentValue: model, options: [{ value: "gemini-4-hydrogen", name: "Gemini 4 Hydrogen" }] },
  { id: "thought_level", name: "Thinking Level", category: "thought_level", type: "select", currentValue: level, options: THOUGHT_LEVELS.map((value) => ({ value, name: value })) },
  { id: "mode", name: "Mode", category: "mode", type: "select", currentValue: mode, options: ["default", "accept-edits", "auto", "plan"].map((value) => ({ value, name: value })) },
];
const state = { model: "gemini-4-hydrogen", level: DEFAULT_LEVEL, mode: "default" };
const sessions = new Map();
let nextSession = 1;
let nextCall = 1;
let nextStep = 1;
let nextRequest = 1000;
const waiting = new Map();
let running; // the newest prompt: { id, cancel(), steer(), finished }
const active = new Set(); // every prompt whose lines still run (a steered one streams on)

const send = (frame) => {
  log({ out: frame });
  process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", ...frame })}\n`);
};
const update = (sessionId, body) => send({ method: "session/update", params: { sessionId, update: body } });
const request = (method, params) =>
  new Promise((resolve) => {
    const id = String(nextRequest++);
    waiting.set(id, resolve);
    send({ id, method, params });
  });
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

const KIND = { read_file: "read", list_directory: "read", search_files: "read", view_file: "read", write_file: "edit", edit_file: "edit", run_command: "execute" };
/** Tools agy's own policy runs unasked whatever their kind (update_steps: recorded 2026-12-11, kind "other", no request_permission). */
const UNASKED = new Set(["update_steps"]);

/** Hook process groups still running: stopped with this fake (agy ends its hooks when it ends). */
const hooks = new Set();
process.on("exit", () => {
  for (const child of hooks) {
    try {
      process.kill(-child.pid, "SIGKILL");
    } catch {}
  }
});

/** agy's PreToolUse hook: the plugin's command, fail-open on any failure (probe 2, H4/H5). */
function runHook(input) {
  const plugin = process.env.FAKE_AGY_PLUGIN;
  if (!plugin) return Promise.resolve(null);
  return new Promise((resolve) => {
    // agy 1.5.25 stops a timed-out or cancelled hook's whole process group (its release notes:
    // "stopping a hook now terminates its entire process group"): the hook runs in a group of its own.
    const child = spawn("sh", ["./scripts/gate.sh"], { cwd: plugin, env: process.env, stdio: ["pipe", "pipe", "ignore"], detached: true });
    hooks.add(child);
    child.on("exit", () => hooks.delete(child));
    const stop = () => {
      try {
        process.kill(-child.pid, "SIGKILL");
      } catch {
        child.kill("SIGKILL");
      }
    };
    let out = "";
    let settled = false;
    const settle = (value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      clearTimeout(killer);
      resolve(value);
    };
    const timer = setTimeout(() => {
      stop();
      settle(null);
    }, Number(process.env.FAKE_AGY_HOOK_TIMEOUT_MS || 600_000));
    const killer = process.env.FAKE_AGY_HOOK_KILL_MS ? setTimeout(stop, Number(process.env.FAKE_AGY_HOOK_KILL_MS)) : undefined;
    child.stdout.on("data", (chunk) => (out += chunk));
    child.on("error", () => settle(null));
    child.on("close", (code) => {
      if (code !== 0) return settle(null);
      try {
        settle(JSON.parse(out));
      } catch {
        settle(null);
      }
    });
    child.stdin.end(JSON.stringify(input));
  });
}

/** One MCP call on the session's `cypher` server (in-process HTTP MCP, or spawned stdio bridge / plugin mcp.sh). */
async function mcpCall(server, name, args) {
  if (server?.type === "http") return mcpHttpCall(server, name, args);
  const env = { ...process.env };
  for (const pair of server.env ?? []) env[pair.name] = pair.value;
  const child = spawn(server.command, server.args ?? [], { cwd: server.cwd, env, stdio: ["pipe", "pipe", "inherit"] });
  let buffer = "";
  const replies = new Map();
  child.stdout.setEncoding("utf8");
  child.stdout.on("data", (chunk) => {
    buffer += chunk;
    let at;
    while ((at = buffer.indexOf("\n")) >= 0) {
      const frame = JSON.parse(buffer.slice(0, at));
      buffer = buffer.slice(at + 1);
      replies.get(frame.id)?.(frame);
    }
  });
  const call = (id, method, params) =>
    new Promise((resolve) => {
      replies.set(id, resolve);
      child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
    });
  await call(1, "initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "fake-agy", version: "0" } });
  // agy cuts every MCP call at 3 minutes (live, agy-round-4 shot 03): FAKE_AGY_MCP_TIMEOUT_MS is that
  // cut. It cancels the request (notifications/cancelled) and closes the server, unless
  // FAKE_AGY_MCP_TIMEOUT_QUIET, which only fails the call (the server stays until agy exits).
  const limit = Number(process.env.FAKE_AGY_MCP_TIMEOUT_MS || 0);
  const pending = call(2, "tools/call", { name, arguments: args });
  const reply = limit ? await Promise.race([pending, new Promise((resolve) => setTimeout(() => resolve(undefined), limit))]) : await pending;
  if (!reply) {
    log({ mcpTimeout: { name } });
    if (!process.env.FAKE_AGY_MCP_TIMEOUT_QUIET) {
      child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", method: "notifications/cancelled", params: { requestId: 2, reason: "context deadline exceeded" } })}\n`);
      child.stdin.end();
    }
    return { content: [{ type: "text", text: 'MCP tool call to server "cypher" timed out after 3m0s: context deadline exceeded' }], isError: true };
  }
  child.stdin.end();
  return reply.result;
}

async function mcpHttpCall(server, name, args) {
  const baseHeaders = { "content-type": "application/json", accept: "application/json, text/event-stream" };
  for (const pair of server.headers ?? []) baseHeaders[pair.name] = pair.value;
  let sessionId;
  const post = async (body, signal) => {
    const headers = { ...baseHeaders, ...(sessionId ? { "mcp-session-id": sessionId } : {}) };
    const response = await fetch(server.url, { method: "POST", headers, body: JSON.stringify(body), signal });
    const sid = response.headers.get("mcp-session-id");
    if (sid) sessionId = sid;
    if (response.status === 202 || response.status === 204) return null;
    if (!response.ok) throw new Error(`HTTP MCP error ${response.status}`);
    return await response.json();
  };
  await post({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-11-25", capabilities: {}, clientInfo: { name: "fake-agy", version: "0" } } });
  await post({ jsonrpc: "2.0", method: "notifications/initialized", params: {} });
  const limit = Number(process.env.FAKE_AGY_MCP_TIMEOUT_MS || 0);
  const ac = new AbortController();
  const pending = post({ jsonrpc: "2.0", id: 2, method: "tools/call", params: { name, arguments: args } }, ac.signal);
  // Keep any late rejection handled if we race past it.
  pending.catch(() => {});
  const reply = limit ? await Promise.race([pending, new Promise((resolve) => setTimeout(() => resolve(undefined), limit))]) : await pending;
  if (!reply) {
    log({ mcpTimeout: { name } });
    if (!process.env.FAKE_AGY_MCP_TIMEOUT_QUIET) {
      ac.abort();
      await post({ jsonrpc: "2.0", method: "notifications/cancelled", params: { requestId: 2, reason: "context deadline exceeded" } }).catch(() => {});
    }
    return { content: [{ type: "text", text: 'MCP tool call to server "cypher" timed out after 3m0s: context deadline exceeded' }], isError: true };
  }
  return reply.result;
}

function output(name, args) {
  if (name === "run_command") return { rawOutput: { output: `Command exited with code 0.\n\nCommand output:\nran: ${args.CommandLine}\r\n`, exit_code: 0 }, content: [{ type: "content", content: { type: "text", text: "ran" } }] };
  if (name === "write_file") return { rawOutput: {}, content: [{ type: "diff", path: args.Path, newText: args.Content ?? "" }] };
  // update_steps completes with neither rawOutput nor content (recorded 2026-12-11).
  if (UNASKED.has(name)) return {};
  return { rawOutput: "Showing lines 1-1 of 1\n1: fake", content: [{ type: "content", content: { type: "text", text: "Showing lines 1-1 of 1\n1: fake" } }] };
}

async function toolCall(session, name, args, options = {}) {
  const id = `call_${nextCall++}`;
  const sessionId = session.id;
  const kind = name.startsWith("mcp_") ? "other" : KIND[name] ?? "other";
  const base = { toolCallId: id, name, args, kind, title: name, rawInput: args };
  let decision = null;
  // agy announces the call as it starts the hook, before any decision (probe 3's wire).
  update(sessionId, { sessionUpdate: "tool_call", ...base, status: "in_progress" });
  if (!options.rogue) {
    const conversationId = options.sub ? "sub-conversation" : sessionId;
    decision = await runHook({ conversationId, rootConversationId: sessionId, hookEventName: "PreToolUse", cwd: session.cwd, workspacePaths: [session.cwd], toolCall: { id, name, args } });
    log({ hook: { id, name, decision } });
  }
  const fail = (text) => update(sessionId, { sessionUpdate: "tool_call_update", ...base, status: "failed", rawOutput: text, content: [{ type: "content", content: { type: "text", text } }] });
  if (decision?.decision === "deny") return fail(`tool call denied by pre-tool hook: ${decision.reason ?? ""}`);
  // agy's own policy (no hook, a failed hook, or the hook's no-opinion `allow`): reads and writes
  // inside the workspace run unasked; anything else asks through request_permission.
  const path = typeof args?.Path === "string" ? args.Path : undefined;
  const ownPolicyRuns = kind === "read" || UNASKED.has(name) || (kind === "edit" && path !== undefined && path.startsWith(`${session.cwd}/`));
  const asks = decision?.decision === "force_ask" || (decision?.decision !== "auto_approve" && !ownPolicyRuns);
  if (asks) {
    const reply = await request("session/request_permission", {
      sessionId,
      toolCall: { sessionUpdate: "tool_call", ...base, status: "pending" },
      options: [
        { optionId: "allow", name: "Allow", kind: "allow_once" },
        { optionId: "deny", name: "Deny", kind: "reject_once" },
      ],
    });
    log({ permission: { id, reply } });
    // A rejected permission is agy's "user rejected this step" (binary strings: policyguardian
    // IsStepUserRejected, "User rejected this step for execution."): the run stops, the model never
    // answers (step 4 live, twice). A hook deny only fails the call.
    if (reply?.outcome?.optionId !== "allow") {
      fail("User rejected this step for execution.");
      return { rejected: true };
    }
    update(sessionId, { sessionUpdate: "tool_call_update", ...base, status: "in_progress" });
  }
  let cypherCall = null;
  if (name.startsWith("mcp_cypher-antigravity_cypher_")) {
    cypherCall = { tool: name.slice("mcp_cypher-antigravity_cypher_".length), args };
  } else if (name.startsWith("mcp_cypher_")) {
    cypherCall = { tool: name.slice("mcp_cypher_".length), args };
  } else if (name === "call_mcp_tool" && (args?.ServerName === "cypher-antigravity_cypher" || args?.ServerName === "cypher") && typeof args?.ToolName === "string" && args.ToolName) {
    let inner = args.Arguments;
    if (typeof inner === "string") {
      try {
        inner = JSON.parse(inner);
      } catch {
        inner = {};
      }
    }
    cypherCall = { tool: args.ToolName, args: inner && typeof inner === "object" && !Array.isArray(inner) ? inner : {} };
  }
  if (cypherCall) {
    let server = session.mcpServers.find((item) => item.name === "cypher");
    if (!server && process.env.FAKE_AGY_PLUGIN) {
      const cfgPath = join(process.env.FAKE_AGY_PLUGIN, "mcp_config.json");
      if (existsSync(cfgPath)) {
        const cfg = JSON.parse(readFileSync(cfgPath, "utf8"));
        const spec = cfg?.mcpServers?.cypher;
        if (spec) server = { name: "cypher-antigravity_cypher", command: spec.command, args: spec.args ?? [], cwd: process.env.FAKE_AGY_PLUGIN };
      }
    }
    const result = await mcpCall(server, cypherCall.tool, cypherCall.args);
    const text = (result?.content ?? []).map((part) => part.text ?? "").join("\n");
    return update(sessionId, { sessionUpdate: "tool_call_update", ...base, status: result?.isError ? "failed" : "completed", rawOutput: text, content: [{ type: "content", content: { type: "text", text } }] });
  }
  update(sessionId, { sessionUpdate: "tool_call_update", ...base, status: "completed", ...output(name, args) });
}

async function prompt(frame) {
  const { sessionId, prompt: parts } = frame.params;
  const session = sessions.get(sessionId);
  const text = parts.filter((part) => part.type === "text").map((part) => part.text).join("");
  const images = parts.filter((part) => part.type === "image");
  const audios = parts.filter((part) => part.type === "audio");
  const resources = parts.filter((part) => part.type === "resource");
  log({
    prompt: {
      text,
      images: images.length,
      imageTypes: images.map((p) => p.mimeType),
      audios: audios.map((p) => ({ mimeType: p.mimeType, bytes: Buffer.from(p.data ?? "", "base64").length })),
      resources: resources.map((p) => ({
        uri: p.resource?.uri,
        mimeType: p.resource?.mimeType,
        bytes: Buffer.from(p.resource?.blob ?? "", "base64").length,
      })),
    },
  });
  // A second prompt mid-turn (out1 turn 6, live 2026-12-08): agy answers the FIRST prompt end_turn at
  // once (~11 ms) while the model call in progress streams on to its end; the queued prompt is read
  // at the next model call. Here: the first prompt's remaining lines are its model call, then its
  // usage_update, then this prompt's lines.
  const previous = running;
  previous?.steer();
  let cancelled = false;
  let steered = false;
  let replied = false;
  let wake;
  let finish;
  const usage = { inputTokens: 100, outputTokens: 10, cachedReadTokens: 5, cachedWriteTokens: 0, thoughtTokens: 2, totalTokens: 115 };
  const turn = {
    id: frame.id,
    finished: new Promise((resolve) => (finish = resolve)),
    cancel: () => {
      cancelled = true;
      wake?.();
    },
    steer: () => {
      if (steered) return;
      steered = true;
      replied = true;
      send({ id: frame.id, result: { stopReason: "end_turn", usage } });
      wake?.();
    },
  };
  running = turn;
  active.add(turn);
  const reply = (stopReason) => {
    if (running === turn) running = undefined;
    active.delete(turn);
    update(sessionId, { sessionUpdate: "usage_update", used: 12000, size: 1048576 });
    if (!replied) send({ id: frame.id, result: { stopReason, usage } });
    finish();
  };
  if (previous) await previous.finished;
  for (const line of text.split("\n")) {
    if (cancelled) return reply("cancelled");
    const [word, ...rest] = line.trim().split(" ");
    const tail = rest.join(" ");
    const parse = () => {
      const [name, ...json] = tail.split(" ");
      return [name, json.length ? JSON.parse(json.join(" ")) : {}];
    };
    if (text.trim().toLowerCase() === "/usage") {
      update(sessionId, {
        sessionUpdate: "agent_message_chunk",
        content: { type: "text", text: "Context usage: 12k / 1M tokens\nAccount quota: 95% remaining" },
        ...(process.env.FAKE_AGY_MESSAGE_IDS ? { messageId: `step-${nextStep++}` } : {}),
      });
      break;
    }
    if (word === "say") {
      update(sessionId, {
        sessionUpdate: "agent_message_chunk",
        content: { type: "text", text: tail },
        ...(process.env.FAKE_AGY_MESSAGE_IDS ? { messageId: `step-${nextStep++}` } : {}),
      });
    } else if (word === "say-id") {
      const [mid, ...msg] = rest;
      update(sessionId, { sessionUpdate: "agent_message_chunk", messageId: mid, content: { type: "text", text: msg.join(" ") } });
    } else if (word === "tool") {
      if ((await toolCall(session, ...parse()))?.rejected) break;
    }
    else if (word === "rogue") await toolCall(session, ...parse(), { rogue: true });
    else if (word === "subtool") await toolCall(session, ...parse(), { sub: true });
    else if (word === "mcp") {
      const [name, args] = parse();
      const hasSessionCypher = session.mcpServers.some((item) => item.name === "cypher");
      const prefix = hasSessionCypher ? "mcp_cypher_" : "mcp_cypher-antigravity_cypher_";
      if ((await toolCall(session, `${prefix}${name}`, args))?.rejected) break;
    } else if (word === "lazy") {
      const [name, args] = parse();
      const hasSessionCypher = session.mcpServers.some((item) => item.name === "cypher");
      const serverName = hasSessionCypher ? "cypher" : "cypher-antigravity_cypher";
      if ((await toolCall(session, "call_mcp_tool", { ServerName: serverName, ToolName: name, Arguments: args }))?.rejected) break;
    } else if (word === "ask") {
      const id = `call_${nextCall++}`;
      update(sessionId, { sessionUpdate: "tool_call", toolCallId: id, name: "ask_question", args: {}, status: "in_progress", kind: "other" });
      const answer = await request("elicitation/create", {
        sessionId,
        toolCallId: id,
        mode: "form",
        message: "The agent has a question.",
        requestedSchema: { type: "object", properties: { q1: { type: "string", title: "Do you prefer red or blue?", oneOf: [{ const: "1", title: "Red" }, { const: "2", title: "Blue" }] }, q1_other: { type: "string", title: "Other" } } },
      });
      update(sessionId, { sessionUpdate: "agent_message_chunk", content: { type: "text", text: `answer ${JSON.stringify(answer)}` } });
    } else if (word === "slow") {
      if (!cancelled && !steered) await new Promise((resolve) => ((wake = resolve), setTimeout(resolve, 10_000)));
    }
  }
  if (cancelled) return reply("cancelled");
  reply("end_turn");
}

async function handle(frame) {
  const method = frame.method;
  const params = frame.params ?? {};
  switch (method) {
    case "initialize": {
      const richMedia = Boolean(process.env.FAKE_AGY_AUDIO) || AGY_VERSION !== "1.5.25";
      return send({
        id: frame.id,
        result: {
          protocolVersion: 1,
          agentCapabilities: {
            loadSession: true,
            promptCapabilities: { image: true, ...(richMedia ? { audio: true, embeddedContext: true } : {}) },
            sessionCapabilities: { resume: {}, close: {}, fork: {} },
            ...(richMedia ? { mcpCapabilities: { http: true } } : {}),
            auth: { logout: {} },
          },
          agentInfo: { name: "Antigravity ACP Server", version: AGY_VERSION },
          authMethods: [{ id: "oauth-personal" }, { id: "oauth-business" }, { id: "gemini-api-key" }, { id: "agent-platform" }],
        },
      });
    }
    case "session/new":
    case "session/resume":
    case "session/fork": {
      if (process.env.FAKE_AGY_SIGNED_OUT) return send({ id: frame.id, error: { code: -32000, message: "Authentication required" } });
      if (method === "session/fork" && process.env.FAKE_AGY_FORK_REJECT && params?._meta?.jetbrains?.air?.fork?.messageId) {
        const mid = params._meta.jetbrains.air.fork.messageId;
        return send({ id: frame.id, error: { code: -32602, message: `fork point message "${mid}" is not a message of this agent` } });
      }
      if (process.env.FAKE_AGY_REJECT_HTTP_MCP && (params.mcpServers ?? []).some((item) => item?.type === "http")) {
        return send({ id: frame.id, error: { code: -32602, message: "Unsupported MCP server transport: http" } });
      }
      const id = method === "session/resume" ? params.sessionId : `a9e1c2d3-000${nextSession++}-4000-8000-00000000000${nextSession}`;
      sessions.set(id, { id, cwd: params.cwd, mcpServers: params.mcpServers ?? [] });
      return send({ id: frame.id, result: { sessionId: id, configOptions: CONFIG(state.model, state.level, state.mode), _meta: { antigravity: { tier: "free-tier" } } } });
    }
    case "session/set_config_option":
      if (params.configId === "thought_level" && !THOUGHT_LEVELS.includes(params.value)) {
        return send({ id: frame.id, error: { code: -32602, message: `thought level "${params.value}" is not offered` } });
      }
      state[params.configId === "thought_level" ? "level" : params.configId] = params.value;
      send({ id: frame.id, result: { configOptions: CONFIG(state.model, state.level, state.mode) } });
      return update(params.sessionId, { sessionUpdate: "config_option_update", configOptions: CONFIG(state.model, state.level, state.mode) });
    case "session/prompt":
      return void prompt(frame);
    case "session/cancel":
      if (!process.env.FAKE_AGY_HANG_CANCEL) for (const turn of active) turn.cancel();
      return;
    case "session/close":
    case "authenticate":
    case "logout":
      return send({ id: frame.id, result: {} });
    default:
      if (frame.id !== undefined) send({ id: frame.id, error: { code: -32601, message: `no ${method}` } });
  }
}

let buffer = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => {
  buffer += chunk;
  let at;
  while ((at = buffer.indexOf("\n")) >= 0) {
    const frame = JSON.parse(buffer.slice(0, at));
    buffer = buffer.slice(at + 1);
    log({ in: frame });
    if (frame.method) void handle(frame);
    else waiting.get(String(frame.id))?.(frame.result), waiting.delete(String(frame.id));
  }
});
process.stdin.on("end", () => process.exit(0));
if (process.env.FAKE_AGY_HANG_CANCEL) process.on("SIGTERM", () => log({ sigterm: true }));
