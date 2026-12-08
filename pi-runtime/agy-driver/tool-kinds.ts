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
import { piTypedCall } from "../claude-driver/tool-kinds.ts";

type Json = Record<string, unknown>;

/** Cypher's own MCP server's name in session/new, and so the prefix of its tools. */
export const CYPHER_SERVER = "cypher";
export const AGY_CYPHER_PREFIX = `mcp_${CYPHER_SERVER}_`;

/** agy's own label on every call; never part of a call's input. */
const AGY_LABEL_KEYS = ["toolSummary"];

/** agy tool → ToolCall kind and the field each of its args fills. Tools not listed are `unknown`. */
export const AGY_TOOL_KINDS: Record<string, { kind: string; fields: Record<string, string> }> = {
  run_command: { kind: "exec", fields: { command: "CommandLine" } },
  read_file: { kind: "readFile", fields: { path: "Path" } },
  view_file: { kind: "readFile", fields: { path: "Path" } },
  write_file: { kind: "writeFile", fields: { path: "Path", content: "Content" } },
};

/** A call's args without agy's own label keys. */
export function agyInput(args: unknown): Json {
  const input = (args && typeof args === "object" && !Array.isArray(args) ? args : {}) as Json;
  return Object.fromEntries(Object.entries(input).filter(([key]) => !AGY_LABEL_KEYS.includes(key)));
}

/** An `mcp_<server>_<tool>` name split by the servers the driver passed (the longest match wins). */
export function agyMcpParts(name: string, servers: readonly string[]): { server: string; tool: string } | undefined {
  if (!name.startsWith("mcp_")) return undefined;
  let best: { server: string; tool: string } | undefined;
  for (const server of [CYPHER_SERVER, ...servers]) {
    const prefix = `mcp_${server}_`;
    if (!name.startsWith(prefix) || name.length === prefix.length) continue;
    if (!best || server.length > best.server.length) best = { server, tool: name.slice(prefix.length) };
  }
  return best;
}

/** The ToolCall body (serde form) for an agy call. */
export function agyToolCall(name: string, args: unknown, servers: readonly string[]): Json {
  const input = agyInput(args);
  const parts = agyMcpParts(name, servers);
  if (parts?.server === CYPHER_SERVER) return piTypedCall(parts.tool, input, []);
  if (parts) return { kind: "mcp", server: parts.server, tool: parts.tool, input };
  const row = AGY_TOOL_KINDS[name];
  if (row) {
    const call: Json = { kind: row.kind };
    for (const [field, arg] of Object.entries(row.fields)) {
      const value = input[arg];
      if (typeof value === "string") call[field] = value;
      else if (field === "path" || field === "command") call[field] = "";
    }
    return call;
  }
  return { kind: "unknown", name, input };
}

/** agy tools that are never a transcript row: the question tool (its elicitation is the dialog). */
export const HIDDEN_TOOLS = new Set(["ask_question"]);
