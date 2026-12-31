/**
 * The Claude driver's adapter of the shared tool module (docs/design/runtimes.md §6.1): one
 * in-process MCP server, `cypher`, built with the Agent SDK's `createSdkMcpServer` + `tool()`
 * from the descriptors offered on "claude" (`offeredOn`).
 *
 * - The descriptor's JSON schema (`parameters`, TypeBox schemas are JSON schema) becomes the zod
 *   shape `tool()` wants (objects, strings with enums/literals, numbers/integers with bounds,
 *   booleans, arrays, unions, optional fields, descriptions); a schema it cannot convert is
 *   refused rather than loosened.
 * - `readOnlyHint` comes from the descriptor's `readOnly` (it only lets Claude Code run the call
 *   beside others, 3b; every decision still comes from the policy).
 * - `promptSnippet` / `promptGuidelines` go into the prompt addendum (§7): MCP has no slot for them.
 * - The handler's `toolUseId` is `extra._meta["claudecode/toolUseId"]` (probe a), `signal` is
 *   `extra.signal`, `progress` goes to the driver's side channel keyed by that id (§6.2).
 * - The handler's `ToolResult` becomes a `CallToolResult` (`content`, `isError`; not
 *   `structuredContent`, which CC would show the model instead of the text); `details` (with
 *   `cypherPermissions`, ToolResult.permission) goes to the driver.
 *
 * The SDK and zod are passed in (`SdkApi`): they live in the Runtime bundle's npm tree, which
 * the driver's entry point resolves; the unit tests pass fakes.
 */
import { modelFacing, offeredOn } from "./tool.ts";
import type { CypherTool, ToolResult } from "./tool.ts";

/** What the adapter needs from `@anthropic-ai/claude-agent-sdk` and `zod`. */
export interface SdkApi {
  createSdkMcpServer(options: { name: string; version?: string; tools?: unknown[]; alwaysLoad?: boolean }): unknown;
  tool(name: string, description: string, shape: Record<string, unknown>, handler: (args: any, extra: any) => Promise<unknown>, extras?: { annotations?: Record<string, unknown> }): unknown;
  z: any;
}

/** What the driver passes: how a handler reaches its chat, and where progress and results go. */
export interface SdkChatSource<Chat> {
  chatFor(toolUseId: string): Chat;
  /** Live output of a call so far (the joined text of the update's content). */
  progress?(toolUseId: string, output: string): void;
  /** The call's result, as its handler returned it (the driver reads `details.cypherPermissions`). */
  result?(toolUseId: string, result: ToolResult): void;
}

export type SdkServer = { type: "sdk"; name: string; instance: unknown };

/** The server, the names its tools carry for the model (`mcp__cypher__<name>`) and their prompt text. */
export interface CypherServer {
  server: SdkServer;
  names: string[];
  addendum: string;
}

const TOOL_USE_ID = "claudecode/toolUseId";

/** A JSON schema as zod; throws for what it cannot express exactly. */
export function zodOf(z: any, schema: any, at = "parameters"): any {
  if (!schema || typeof schema !== "object") throw new Error(`${at}: not a schema`);
  const described = (value: any) => (typeof schema.description === "string" ? value.describe(schema.description) : value);
  if ("const" in schema) return described(z.literal(schema.const));
  if (Array.isArray(schema.enum)) {
    if (schema.enum.every((item: unknown) => typeof item === "string")) return described(z.enum(schema.enum));
    return described(z.union(schema.enum.map((item: unknown) => z.literal(item))));
  }
  const union = schema.anyOf ?? schema.oneOf;
  if (Array.isArray(union)) {
    const members = union.map((member: any, index: number) => zodOf(z, member, `${at}|${index}`));
    if (members.length === 1) return described(members[0]);
    if (union.every((member: any) => "const" in member && typeof member.const === "string")) return described(z.enum(union.map((member: any) => member.const)));
    return described(z.union(members));
  }
  switch (schema.type) {
    case "string": {
      let value = z.string();
      if (typeof schema.minLength === "number") value = value.min(schema.minLength);
      if (typeof schema.maxLength === "number") value = value.max(schema.maxLength);
      if (typeof schema.pattern === "string") value = value.regex(new RegExp(schema.pattern));
      return described(value);
    }
    case "number":
    case "integer": {
      let value = schema.type === "integer" ? z.number().int() : z.number();
      if (typeof schema.minimum === "number") value = value.min(schema.minimum);
      if (typeof schema.maximum === "number") value = value.max(schema.maximum);
      if (typeof schema.exclusiveMinimum === "number") value = value.gt(schema.exclusiveMinimum);
      if (typeof schema.exclusiveMaximum === "number") value = value.lt(schema.exclusiveMaximum);
      return described(value);
    }
    case "boolean":
      return described(z.boolean());
    case "null":
      return described(z.null());
    case "array": {
      let value = z.array(schema.items ? zodOf(z, schema.items, `${at}[]`) : z.unknown());
      if (typeof schema.minItems === "number") value = value.min(schema.minItems);
      if (typeof schema.maxItems === "number") value = value.max(schema.maxItems);
      return described(value);
    }
    case "object": {
      const shape = shapeOf(z, schema, at);
      const value = schema.additionalProperties === false || schema.additionalProperties === undefined ? z.object(shape) : z.object(shape).passthrough();
      return described(value);
    }
  }
  throw new Error(`${at}: a schema the Claude adapter cannot convert (${JSON.stringify(schema).slice(0, 120)})`);
}

/** An object schema's properties as a zod raw shape (what `tool()` takes). */
export function shapeOf(z: any, schema: any, at = "parameters"): Record<string, unknown> {
  if (schema?.type !== "object") throw new Error(`${at}: a tool's parameters must be an object schema`);
  const required = new Set<string>(Array.isArray(schema.required) ? schema.required : []);
  const shape: Record<string, unknown> = {};
  for (const [key, property] of Object.entries(schema.properties ?? {})) {
    const value = zodOf(z, property, `${at}.${key}`);
    shape[key] = required.has(key) ? value : value.optional();
  }
  return shape;
}

/** The joined text of a result's content parts. */
const textOf = (result: ToolResult | undefined): string =>
  (result?.content ?? [])
    .filter((part) => part.type === "text" && typeof part.text === "string")
    .map((part) => part.text)
    .join("\n");

/**
 * A handler's result as MCP's CallToolResult: its text and image parts, and whether it failed. Not
 * `structuredContent`: Claude Code hands that to the model instead of the text (live smoke,
 * 2026-11-26: bash's `{output, exit_code, …}` JSON), while on Pi the model reads the text.
 */
export function callToolResult(result: ToolResult): Record<string, unknown> {
  const content = (result.content ?? []).flatMap((part): Array<{ type: "text"; text: string } | { type: "image"; data: string; mimeType: string }> => {
    if (part.type === "text" && typeof part.text === "string") {
      return [{ type: "text", text: part.text }];
    }
    if (part.type === "image" && typeof part.data === "string" && typeof part.mimeType === "string") {
      return [{ type: "image", data: part.data, mimeType: part.mimeType }];
    }
    return [];
  });
  return {
    content: content.length ? content : [{ type: "text", text: "" }],
    ...(result.isError ? { isError: true } : {}),
  };
}

/** The prompt text MCP cannot carry, for the addendum (§7). */
export function promptAddendum(tools: readonly CypherTool<any, any>[]): string {
  const lines: string[] = [];
  for (const tool of tools) {
    const facing = modelFacing(tool) as { promptSnippet?: string; promptGuidelines?: string[] };
    if (!facing.promptSnippet && !facing.promptGuidelines?.length) continue;
    lines.push(`- mcp__cypher__${tool.name}${facing.promptSnippet ? `: ${facing.promptSnippet}` : ""}`);
    for (const guideline of facing.promptGuidelines ?? []) lines.push(`  - ${guideline}`);
  }
  return lines.length ? `Notes on Cypher's tools:\n${lines.join("\n")}` : "";
}

export function sdkServer<Chat>(sdk: SdkApi, tools: readonly CypherTool<any, Chat>[], source: SdkChatSource<Chat>): CypherServer {
  const offered = tools.filter((tool) => offeredOn(tool, "claude"));
  const seen = new Set<string>();
  const registered = offered.map((descriptor) => {
    if (seen.has(descriptor.name)) throw new Error(`Two Cypher tools are named ${descriptor.name}.`);
    seen.add(descriptor.name);
    const shape = shapeOf(sdk.z, descriptor.parameters, descriptor.name);
    return sdk.tool(
      descriptor.name,
      descriptor.description,
      shape,
      async (args: unknown, extra: any) => {
        const toolUseId = String(extra?._meta?.[TOOL_USE_ID] ?? "");
        let result: ToolResult;
        try {
          result = await descriptor.handler(args, {
            signal: extra?.signal,
            toolUseId,
            chat: source.chatFor(toolUseId),
            progress: source.progress ? (update) => source.progress!(toolUseId, textOf(update)) : undefined,
          });
        } catch (error) {
          // Pi reports a thrown tool error as an error result with its message; so does the SDK path.
          result = { content: [{ type: "text", text: error instanceof Error ? error.message : String(error) }], isError: true };
        }
        source.result?.(toolUseId, result);
        return callToolResult(result);
      },
      { annotations: { readOnlyHint: descriptor.readOnly === true } },
    );
  });
  const instance = sdk.createSdkMcpServer({ name: "cypher", version: "1.0.0", tools: registered, alwaysLoad: true });
  return {
    server: instance as SdkServer,
    names: offered.map((tool) => `mcp__cypher__${tool.name}`),
    addendum: promptAddendum(offered),
  };
}
