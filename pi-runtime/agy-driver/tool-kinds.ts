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
