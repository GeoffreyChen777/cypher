/**
 * What a Claude Code tool call becomes in Cypher's transcript: (tool name, input) → the
 * proto's `ToolCall` (serde form, `kind`-tagged). Pinned by
 * protocol/vectors/tool-kinds-v1.json (`runtime: "claude"` rows; docs/design/runtimes.md §4).
 * Cypher's own tools arrive as `mcp__cypher__<name>`: the prefix is stripped and the rest
 * decodes exactly as the Pi harness decodes its twin (crates/harness/src/pi/wire.rs
 * `pi_typed_call`, the `runtime: "pi"` rows).
 */

/** The live plan's tool id (crates/proto LIVE_PLAN_TOOL_ID): TodoWrite always reports under it. */
export const LIVE_PLAN_TOOL_ID = "acp-plan";
export const CYPHER_PREFIX = "mcp__cypher__";

type Json = Record<string, unknown>;

const str = (input: Json, key: string): string | undefined => {
  const value = input[key];
  return typeof value === "string" && value !== "" ? value : undefined;
};

/** An owner server's `mcp__<server>__<tool>` name (wire.rs `mcp_tool_parts`): the longest listed server wins, else the first `__`. */
export function mcpToolParts(name: string, servers: readonly string[]): { server: string; tool: string } | undefined {
  if (!name.startsWith("mcp__")) return undefined;
  const rest = name.slice(5);
  const sanitize = (server: string) => server.replace(/[^A-Za-z0-9_]/g, "_");
  let best: { server: string; tool: string } | undefined;
  for (const server of servers) {
    const prefix = `${sanitize(server)}__`;
    if (!rest.startsWith(prefix)) continue;
    const tool = rest.slice(prefix.length);
    if (tool && (!best || server.length > best.server.length)) best = { server, tool };
  }
  if (best) return best;
  const at = rest.indexOf("__");
  if (at <= 0) return undefined;
  const tool = rest.slice(at + 2);
  return tool ? { server: rest.slice(0, at), tool } : undefined;
}

/** A Pi tool name and its input (pi_typed_call). */
export function piTypedCall(name: string, input: Json, servers: readonly string[]): Json {
  switch (name) {
    case "bash":
      return { kind: "exec", command: str(input, "command") ?? "" };
    case "read":
      return { kind: "readFile", path: str(input, "path") ?? "" };
    case "write":
      return { kind: "writeFile", path: str(input, "path") ?? "" };
    case "edit":
      return { kind: "editFile", path: str(input, "path") ?? "" };
    case "grep": {
      const path = str(input, "path");
      return { kind: "search", pattern: str(input, "pattern") ?? "", ...(path ? { path } : {}) };
    }
    case "find":
      return { kind: "glob", pattern: str(input, "pattern") ?? "" };
    case "ls": {
      const path = str(input, "path");
      return { kind: "search", pattern: "", ...(path ? { path } : {}) };
    }
    case "web_search":
      if (str(input, "query")) return { kind: "webSearch", query: str(input, "query") };
  }
  const parts = mcpToolParts(name, servers);
  if (parts) return { kind: "mcp", server: parts.server, tool: parts.tool, input };
  return { kind: "unknown", name, input };
}

/** The `ToolCall` id and body a Claude Code `tool_use` block reports. */
export function claudeToolCall(id: string, name: string, rawInput: unknown, servers: readonly string[]): { id: string; call: Json } {
  const input = (rawInput && typeof rawInput === "object" ? rawInput : {}) as Json;
  if (name.startsWith(CYPHER_PREFIX)) return { id, call: piTypedCall(name.slice(CYPHER_PREFIX.length), input, []) };
  switch (name) {
    case "Read":
      return { id, call: { kind: "readFile", path: str(input, "file_path") ?? "" } };
    case "Glob":
      return { id, call: { kind: "glob", pattern: str(input, "pattern") ?? "" } };
    case "WebSearch":
      if (str(input, "query")) return { id, call: { kind: "webSearch", query: str(input, "query") } };
      break;
    case "WebFetch": {
      const prompt = str(input, "prompt");
      return { id, call: { kind: "webFetch", url: str(input, "url") ?? "", ...(prompt ? { prompt } : {}) } };
    }
    case "TodoWrite": {
      const todos = Array.isArray(input.todos) ? (input.todos as Json[]) : [];
      const items = todos.map((todo) => ({ text: typeof todo?.content === "string" ? todo.content : "", done: todo?.status === "completed" }));
      return { id: LIVE_PLAN_TOOL_ID, call: { kind: "todo", items } };
    }
    case "Artifact": {
      // CC's own bookkeeping keys (`__artifact*`) are not the call's input.
      const kept = Object.fromEntries(Object.entries(input).filter(([key]) => !key.startsWith("__artifact")));
      return { id, call: { kind: "unknown", name, input: kept } };
    }
  }
  const parts = name.startsWith("mcp__") ? mcpToolParts(name, servers) : undefined;
  if (parts) return { id, call: { kind: "mcp", server: parts.server, tool: parts.tool, input } };
  return { id, call: { kind: "unknown", name, input } };
}
