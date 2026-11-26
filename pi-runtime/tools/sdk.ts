/**
 * The Claude driver's adapter of the shared tool module (docs/design/runtimes.md
 * §6.1). STUB: phase 1 only fixes the interface; phase 2 fills it in.
 *
 * TODO(phase 2):
 * - build one in-process server with the Agent SDK's `createSdkMcpServer({ name: "cypher", tools })`,
 *   each descriptor offered on "claude" (`offeredOn`) through `tool(name, description, zodShape, handler,
 *   { annotations: { readOnlyHint: descriptor.readOnly === true } })` — `readOnlyHint` only lets Claude Code
 *   run the call beside others (3b); every decision still comes from the policy's PreToolUse hook;
 * - convert the descriptor's JSON schema (`parameters`) to the zod shape `tool()` wants (objects, strings
 *   with enums/literals, numbers/integers with bounds, booleans, arrays, optional fields, descriptions);
 *   refuse a schema it cannot convert rather than loosen it;
 * - fold `promptSnippet` / `promptGuidelines` into the prompt addendum (§7), since MCP has no slot for them;
 * - map the handler's `ToolResult` to `CallToolResult` (`content`, `isError`, `structuredContent`) and
 *   `details.cypherPermissions` to the driver's tool row;
 * - `toolUseId` from `extra._meta` or the PreToolUse record of the same call (§6.2, not yet verified);
 *   `progress` to the driver's side channel keyed by it; `signal` from `extra.signal`.
 */
import type { CypherTool } from "./tool.ts";

/** What the driver passes for each chat: how a handler reaches it (built per session in phase 2). */
export interface SdkChatSource<Chat> {
  chatFor(toolUseId: string): Chat;
}

/** The SDK server's config (`McpSdkServerConfigWithInstance` in phase 2). */
export type SdkServer = { type: "sdk"; name: string; instance: unknown };

export function sdkServer<Chat>(_tools: readonly CypherTool<any, Chat>[], _source: SdkChatSource<Chat>): SdkServer {
  throw new Error("The Claude runtime's tool server is not built yet (docs/design/runtimes.md §13, phase 2).");
}
