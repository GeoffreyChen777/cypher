/**
 * What an Antigravity (agy) tool call becomes in Cypher's transcript: (agy tool name, args) →
 * the proto's `ToolCall` (serde form, `kind`-tagged). Pinned by the `toolKinds` of
 * protocol/vectors/agy-acp-v1.json and the `runtime: "agy"` rows of
 * protocol/vectors/tool-kinds-v1.json (docs/design/antigravity.md §3).
 *
 * One table, no per-call branches: each agy tool names its ToolCall kind and which arg is which
 * field. agy's own `toolSummary` (a label agy adds to every call) is never part of the input.
 * Client MCP tools arrive as `mcp_<server>_<tool>`; server names may contain `_`, so the longest
 * server the driver passed in session/new wins. Cypher's own server is `cypher`: its tools decode
 * exactly as the Pi harness decodes its twin (claude-driver/tool-kinds.ts `piTypedCall`).
 */
import { LIVE_PLAN_TOOL_ID, piTypedCall } from "../claude-driver/tool-kinds.ts";

type Json = Record<string, unknown>;

/** Cypher's own MCP server names: global plugin 1.0.3+ (`cypher-antigravity_cypher`) and legacy session/new (`cypher`). */
export const CYPHER_SERVER = "cypher";
export const CYPHER_PLUGIN_SERVER = "cypher-antigravity_cypher";
export const CYPHER_SERVERS: readonly string[] = [CYPHER_PLUGIN_SERVER, CYPHER_SERVER];
export const AGY_LEGACY_CYPHER_PREFIX = `mcp_${CYPHER_SERVER}_`;
export const AGY_PLUGIN_CYPHER_PREFIX = `mcp_${CYPHER_PLUGIN_SERVER}_`;
/** Active prefix for Cypher's own MCP tools on agy (global plugin 1.0.3+ namespaces as `cypher-antigravity_cypher`). */
export const AGY_CYPHER_PREFIX = AGY_PLUGIN_CYPHER_PREFIX;

/** Whether `server` is Cypher's own MCP server (plugin-namespaced or legacy session/new). */
export function isCypherServer(server: string): boolean {
  return server === CYPHER_PLUGIN_SERVER || server === CYPHER_SERVER;
}

/** Strip Cypher's agy MCP tool prefix (plugin-namespaced or legacy) and return the bare tool name. */
export function cypherToolName(name: string): string | undefined {
  for (const prefix of [AGY_PLUGIN_CYPHER_PREFIX, AGY_LEGACY_CYPHER_PREFIX]) {
    if (name.startsWith(prefix) && name.length > prefix.length) return name.slice(prefix.length);
  }
  return undefined;
}

/** agy's own label on every call; never part of a call's input. */
const AGY_LABEL_KEYS = ["toolSummary"];

/**
 * agy tool → ToolCall kind and, per field, the args that may fill it (the first present wins; agy's
 * names from live frames, else from its binary, R4). Tools not listed are `unknown`; a listing
 * (`list_dir`) has no ToolCall kind, so it stays generic while the policy reads it as Pi's `ls`.
 */
export const AGY_TOOL_KINDS: Record<string, { kind: string; fields: Record<string, string | string[]> }> = {
  run_command: { kind: "exec", fields: { command: "CommandLine" } },
  read_file: { kind: "readFile", fields: { path: "Path" } },
  view_file: { kind: "readFile", fields: { path: ["AbsolutePath", "Path"] } },
  view_file_outline: { kind: "readFile", fields: { path: ["AbsolutePath", "Path", "File"] } },
  view_code_item: { kind: "readFile", fields: { path: ["File", "AbsolutePath", "Path"] } },
  grep_search: { kind: "search", fields: { pattern: ["Query", "Pattern"], path: ["SearchPath", "SearchDirectory", "Path"] } },
  find_by_name: { kind: "glob", fields: { pattern: ["Pattern"] } },
  write_file: { kind: "writeFile", fields: { path: "Path", content: "Content" } },
};

/**
 * agy tools that report the live plan, as Claude's TodoWrite does: the call becomes the `todo`
 * ToolCall under LIVE_PLAN_TOOL_ID (the engine refreshes that one row in place) and its result has
 * no output, it only resolves that row (mapper.ts). Per tool: the arg holding the full ordered list (each call replaces the
 * previous one), and each item's text and status args. `update_steps` recorded live 2026-12-11
 * (protocol/vectors/agy-update-steps-v1.json): `{steps: [{title, status}]}`, status one of
 * pending, in_progress, done, skipped, failed (agy 1.5.25's schema: required, at most 12 steps).
 */
export const AGY_PLAN_TOOLS: Record<string, { list: string; text: string; status: string }> = {
  update_steps: { list: "steps", text: "title", status: "status" },
};

/**
 * A plan step's status → TodoItem (which has only `text` and `done`). `done` is the one finished
 * state, as TodoWrite's `completed`; `pending` and `in_progress` are open steps (TodoWrite's
 * in_progress is not shown either). A status TodoItem cannot carry is kept in the step's text
 * (`<title> (<status>)`) and the step stays open: agy itself counts skipped and failed steps apart
 * from done ones ("N/M steps, plus any skipped or failed count"). A status not in this table is
 * kept the same way, so nothing agy says is dropped.
 */
export const AGY_STEP_STATUS: Record<string, { done: boolean; shown?: boolean }> = {
  pending: { done: false },
  in_progress: { done: false },
  done: { done: true },
  skipped: { done: false, shown: true },
  failed: { done: false, shown: true },
};

/** A plan tool's items (`todo` ToolCall items) from its list arg. */
function planItems(row: { list: string; text: string; status: string }, input: Json): { text: string; done: boolean }[] {
  const list = Array.isArray(input[row.list]) ? (input[row.list] as unknown[]) : [];
  return list.map((raw) => {
    const item = (raw && typeof raw === "object" ? raw : {}) as Json;
    const title = typeof item[row.text] === "string" ? (item[row.text] as string) : "";
    const status = typeof item[row.status] === "string" ? (item[row.status] as string) : "";
    const known = AGY_STEP_STATUS[status];
    const shown = status !== "" && (!known || known.shown);
    return { text: shown ? `${title} (${status.replaceAll("_", " ")})` : title, done: known?.done ?? false };
  });
}

/** Fields a ToolCall kind always carries (empty when no arg fills them). */
const REQUIRED_FIELDS = new Set(["path", "command", "pattern"]);
/** Fields that are optional for a kind (left out when no arg fills them). */
const OPTIONAL_FIELDS: Record<string, string[]> = { search: ["path"] };

/** A call's args without agy's own label keys. */
export function agyInput(args: unknown): Json {
  const input = (args && typeof args === "object" && !Array.isArray(args) ? args : {}) as Json;
  return Object.fromEntries(Object.entries(input).filter(([key]) => !AGY_LABEL_KEYS.includes(key)));
}

/** An `mcp_<server>_<tool>` name split by the servers the driver passed (the longest match wins). */
export function agyMcpParts(name: string, servers: readonly string[]): { server: string; tool: string } | undefined {
  if (!name.startsWith("mcp_")) return undefined;
  let best: { server: string; tool: string } | undefined;
  for (const server of [...CYPHER_SERVERS, ...servers]) {
    const prefix = `mcp_${server}_`;
    if (!name.startsWith(prefix) || name.length === prefix.length) continue;
    if (!best || server.length > best.server.length) best = { server, tool: name.slice(prefix.length) };
  }
  return best;
}

/**
 * agy's lazy MCP calls: a built-in tool that names the server, the tool and its arguments
 * (`call_mcp_tool {ServerName, ToolName, Arguments}`, json tags read from agy 1.5.25's binary).
 * Per field, the args that may fill it (the first present wins). One table for the transcript
 * (agyToolCall) and the policy (policy-host.ts `AGY_POLICY_TOOLS`, `as: "mcp-call"`).
 */
export const AGY_MCP_CALLS: Record<string, { server: string[]; tool: string[]; args: string[] }> = {
  call_mcp_tool: { server: ["ServerName"], tool: ["ToolName"], args: ["Arguments"] },
};

const firstArg = (input: Json, keys: readonly string[]): unknown => keys.map((key) => input[key]).find((value) => value !== undefined && value !== "");

/**
 * The call a lazy MCP call makes: its server, tool and arguments (an object, or a JSON string of
 * one, with agy's label keys dropped), when the server is Cypher's or one this chat passed and
 * both names are readable; else undefined (the call stays itself: the owner decides, the
 * transcript shows `call_mcp_tool`).
 */
export function agyMcpCall(
  row: { server: readonly string[]; tool: readonly string[]; args: readonly string[] },
  args: unknown,
  servers: readonly string[],
): { server: string; tool: string; input: Json } | undefined {
  const input = agyInput(args);
  const server = firstArg(input, row.server);
  const tool = firstArg(input, row.tool);
  if (typeof server !== "string" || typeof tool !== "string" || !tool) return undefined;
  if (!isCypherServer(server) && !servers.includes(server)) return undefined;
  let inner = firstArg(input, row.args);
  if (typeof inner === "string") {
    try {
      inner = JSON.parse(inner);
    } catch {
      inner = undefined;
    }
  }
  return { server, tool, input: inner && typeof inner === "object" && !Array.isArray(inner) ? agyInput(inner) : {} };
}

/**
 * A lazy MCP call (`AGY_MCP_CALLS`) resolved to its eager form (`mcp_<server>_<tool>` with its
 * unwrapped arguments) when the server is Cypher's or one this chat passed and both names are
 * readable; any other call stays itself with agy's label keys dropped. Shared by the policy
 * (`AgyPolicy.resolveCall`) and the driver's MCP bridge check (`Driver.hookDecision`).
 */
export function agyResolvedCall(name: string, args: unknown, servers: readonly string[]): [string, Json] {
  const row = AGY_MCP_CALLS[name];
  const call = row ? agyMcpCall(row, args, servers) : undefined;
  return call ? [`mcp_${call.server}_${call.tool}`, call.input] : [name, agyInput(args)];
}

/**
 * The transcript row id and ToolCall for an agy call: a plan tool reports under LIVE_PLAN_TOOL_ID
 * (as TodoWrite on Claude), every other call under its own toolCallId.
 */
export function agyToolRow(id: string, name: string, args: unknown, servers: readonly string[]): { id: string; call: Json } {
  return { id: AGY_PLAN_TOOLS[name] ? LIVE_PLAN_TOOL_ID : id, call: agyToolCall(name, args, servers) };
}

/**
 * Inputs the agy driver gives a Cypher tool when the model leaves them out: on agy a subagent runs in
 * the background unless the call says `async: false` (AGY_MCP_CALL_CAP_MS; subagents.ts). The chip's
 * input carries the default too, so the clients read the call as the background run it is
 * (crates/proto view/tool_chips.rs reads `async`, default false): a started background subagent showed
 * ✓ as if it had finished (audit A14a).
 */
export const AGY_CYPHER_INPUT_DEFAULTS: Readonly<Record<string, Json>> = { subagent: { async: true } };

/** The ToolCall body (serde form) for an agy call. */
export function agyToolCall(name: string, args: unknown, servers: readonly string[]): Json {
  const input = agyInput(args);
  const plan = AGY_PLAN_TOOLS[name];
  if (plan) return { kind: "todo", items: planItems(plan, input) };
  // A lazy MCP call shows as the call it makes, exactly as the eager `mcp_<server>_<tool>` form.
  const lazy = AGY_MCP_CALLS[name] ? agyMcpCall(AGY_MCP_CALLS[name], input, servers) : undefined;
  if (lazy && isCypherServer(lazy.server)) return piTypedCall(lazy.tool, { ...AGY_CYPHER_INPUT_DEFAULTS[lazy.tool], ...lazy.input }, []);
  if (lazy) return { kind: "mcp", server: lazy.server, tool: lazy.tool, input: lazy.input };
  const parts = agyMcpParts(name, servers);
  if (parts && isCypherServer(parts.server)) return piTypedCall(parts.tool, { ...AGY_CYPHER_INPUT_DEFAULTS[parts.tool], ...input }, []);
  if (parts) return { kind: "mcp", server: parts.server, tool: parts.tool, input };
  const row = AGY_TOOL_KINDS[name];
  if (row) {
    const call: Json = { kind: row.kind };
    for (const [field, args] of Object.entries(row.fields)) {
      const value = (Array.isArray(args) ? args : [args]).map((arg) => input[arg]).find((item) => typeof item === "string");
      if (typeof value === "string") call[field] = value;
      else if (REQUIRED_FIELDS.has(field) && !OPTIONAL_FIELDS[row.kind]?.includes(field)) call[field] = "";
    }
    return call;
  }
  return { kind: "unknown", name, input };
}

/** agy tools that are never a transcript row: the question tool (its elicitation is the dialog). */
export const HIDDEN_TOOLS = new Set(["ask_question"]);

/**
 * A refusal as agy's model reads it. agy hands the model every hook deny as "tool call denied by
 * pre-tool hook: <reason>", and the model repeated that plumbing to the owner (audit A21). The
 * reason is Cypher's permission decision (often the owner's own click), so it says so, in the words
 * Pi and Claude chats get, for every deny the hook returns.
 */
export const AGY_DENY_FRAME = { head: "Cypher's permission check (not an error): ", tail: " When you tell the user, say it was not allowed (or that they declined it), not that a hook blocked it." } as const;
export function agyDenyReason(reason: string): string {
  return reason.startsWith(AGY_DENY_FRAME.head) ? reason : `${AGY_DENY_FRAME.head}${reason}${AGY_DENY_FRAME.tail}`;
}
/** The reason itself, as the owner's chip shows it (mapper.ts): without the words meant for the model. */
export function agyDenyUnwrap(text: string): string {
  if (!text.startsWith(AGY_DENY_FRAME.head)) return text;
  const inner = text.slice(AGY_DENY_FRAME.head.length);
  return inner.endsWith(AGY_DENY_FRAME.tail) ? inner.slice(0, -AGY_DENY_FRAME.tail.length) : inner;
}

/**
 * Per-tool notes appended to Cypher tool descriptions on Antigravity (`tools/list`).
 * Plugin 1.0.3 (`mcp_config.json` with `timeoutSeconds: -1`) lifts agy's 3-minute MCP cap, so
 * `bash` and `codemode` no longer carry a 3-minute cap warning; `subagent` still defaults to
 * background execution (`async: true`) for non-blocking delegation.
 */
export const AGY_CAP_NOTES: Readonly<Record<string, string>> = {
  subagent: "On Antigravity a subagent runs in the background by default (async=true) and delivers its result when finished; pass async=false to wait for it directly.",
};
/** A Cypher tool's description as agy's model reads it. */
export function agyToolDescription(name: string, description: string | undefined): string {
  const note = AGY_CAP_NOTES[name];
  return note ? `${description ?? ""}\n\n${note}`.trim() : (description ?? "");
}
