/**
 * The shape every Cypher tool is defined in, once, for both runtimes
 * (docs/design/runtimes.md §6.1): what the model sees (name, description,
 * JSON schema, prompt text) and one handler. Two adapters register it: the Pi
 * extension (`pi.ts`, Pi's `registerTool`) and, from phase 2, the Claude
 * driver's in-process SDK server (`sdk.ts`, `createSdkMcpServer` + `tool()`).
 *
 * The handler never sees a runtime's own objects except through `chat`, which
 * each adapter builds: on Pi from the `ExtensionContext`, on the Claude
 * runtime from the driver's session.
 *
 * The bot and memory tools ship inside the desktop app, not this bundle
 * (crates/harness/src/pi/bot-tools.ts, memory.ts); they follow this shape
 * structurally with their own copy of the few lines they need, so neither
 * side depends on the other's version (§6.1, "Where each tool ships").
 */

/** A part of a tool's result, as Pi and MCP both carry it. */
export type ToolContent = { type: string; text?: string; [key: string]: unknown };

/** A tool's result: Pi's `AgentToolResult` and an MCP `CallToolResult` both read these fields. */
export type ToolResult = { content: ToolContent[]; details?: unknown; isError?: boolean; structuredContent?: unknown };

/** Live output for the call's row (Pi's `onUpdate`; the driver's `ToolProgress` side channel, §6.2). */
export type ToolProgress = (update: ToolResult) => void;

/** One call of a tool. */
export interface ToolCall<Chat> {
  signal?: AbortSignal;
  progress?: ToolProgress;
  /** The runtime's id for this call: Pi's `toolCallId`, the SDK's `tool_use_id`. */
  toolUseId: string;
  chat: Chat;
}

/** Which runtime's adapter offers a tool (D3: Claude chats read and glob with Claude Code's own `Read` and `Glob`). */
export type RuntimeName = "pi" | "claude";

export interface CypherTool<Args = any, Chat = unknown> {
  name: string;
  label: string;
  description: string;
  /** JSON schema of the arguments (TypeBox schemas are JSON schema). */
  parameters: object;
  promptSnippet?: string;
  promptGuidelines?: string[];
  /** Pi's exposure; `model-only` keeps the tool out of codemode scripts. */
  exposure?: "model-only";
  /** Safe to run beside other calls: the SDK adapter sets `readOnlyHint` from it (§6.1). Policy never reads it. */
  readOnly?: boolean;
  /** The runtimes that offer it; all when left out. */
  runtimes?: readonly RuntimeName[];
  /**
   * Fields only Pi reads (its renderers, `prepareArguments`, `outputSchema`, …),
   * carried as Pi's own factories made them so the Pi adapter registers exactly
   * what Pi's built-in tool would.
   */
  pi?: Record<string, unknown>;
  handler(args: Args, call: ToolCall<Chat>): Promise<ToolResult>;
}

/** The descriptor's own fields: everything a runtime does not read as tool data. */
const OWN = new Set(["handler", "readOnly", "runtimes", "pi"]);

/** The fields of a descriptor a runtime's registration takes as they are (name, label, description, schema, prompt text, exposure). */
export function modelFacing(tool: CypherTool<any, any>): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(tool)) if (!OWN.has(key) && value !== undefined) out[key] = value;
  return out;
}

/** Whether `runtime` offers `tool`. */
export function offeredOn(tool: CypherTool<any, any>, runtime: RuntimeName): boolean {
  return !tool.runtimes || tool.runtimes.includes(runtime);
}

/**
 * A descriptor from one of Pi's own tool definitions (`createReadToolDefinition`, …):
 * its model-facing fields as they are, the rest kept for the Pi adapter, `fields`
 * (the handler, overrides) on top.
 */
export function fromPiDefinition<Args, Chat>(
  definition: { name: string; label: string; description: string; parameters: unknown; promptSnippet?: string; promptGuidelines?: string[]; execute?: unknown },
  fields: Partial<CypherTool<Args, Chat>> & Pick<CypherTool<Args, Chat>, "handler">,
): CypherTool<Args, Chat> {
  const { execute: _execute, ...pi } = definition;
  return {
    name: definition.name,
    label: definition.label,
    description: definition.description,
    parameters: definition.parameters as object,
    promptSnippet: definition.promptSnippet,
    promptGuidelines: definition.promptGuidelines,
    pi,
    ...fields,
  };
}
