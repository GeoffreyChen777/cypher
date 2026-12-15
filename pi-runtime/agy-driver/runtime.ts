/**
 * The agy driver's real dependencies (the permission library, Cypher's tools, the judge through
 * Pi's model runtime) and its stdio loop. main.mjs installs the module resolution first.
 *
 * The judge (the reviewing model of runtimes.md §5) never runs on agy: agy is an agent, not a
 * model endpoint Cypher may call (antigravity.md §0). It runs on the policy's configured judge
 * model (`judge.model`, `provider/id` through Pi's model runtime, or `claude-bridge/<id>` as a
 * one-off Claude Code query), else on the start config's `judgeModel` (the engine's pick, e.g. the
 * owner's default Pi model); with neither, there is no judge and reviews go to the owner.
 */
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { getAgentDir } from "@earendil-works/pi-coding-agent";

import { permissionControlEnabled } from "../policy/config.ts";
import { offeredCheckedTools } from "../tools/checked-tools.ts";
import { goalTools } from "../tools/goal.ts";
import type { CypherTool } from "../tools/tool.ts";
import { chatPermissions } from "../claude-driver/claude-host.ts";
import { piModelRegistry } from "../claude-driver/models.ts";
import { CLAUDE_BRIDGE, oneOffDir, oneOffEnv, sdkStream } from "../features/claude-one-off.ts";
import { bundledAgentsDir } from "../tools/subagent.ts";
import { Driver } from "./driver.ts";
import { agySubagents } from "./subagents.ts";
import type { AgySubagents } from "./subagents.ts";
import type { StartConfig } from "./driver.ts";

/** Descriptors an app-shipped file exports (`BOT_TOOL_DESCRIPTORS`, `MEMORY_TOOL_DESCRIPTORS`, runtimes.md §6.1). */
async function descriptorsFrom(module: string | null | undefined, name: string): Promise<CypherTool<any, any>[]> {
  if (!module) return [];
  const loaded = await import(pathToFileURL(module).href);
  const list = loaded[name];
  if (!Array.isArray(list)) throw new Error(`${module} exports no ${name}`);
  return list;
}

/**
 * Cypher's tools on agy (the tool split, docs/development/agy-tool-split.md): runtimes.md §6 minus
 * the file tools (agy's own read_file, write_file, edit_file, decided by the hook as Pi's), minus
 * ls/grep/find (bash does them; agy 1.5.25 retired its own) and minus ask_user (agy's ask_question
 * is the dialog). `bash` replaces agy's run_command (denied by the hook with a pointer here): the
 * very tool Pi's chats run, so the same sandbox, cards and "allow for this chat" grants.
 * `request_permission` stays: its grants are the ones the hook's decisions read. The subagent tool
 * and its messaging tools (N5) are the shared ones; agy's own subagents are denied.
 */
export const AGY_CHECKED_TOOLS = ["bash", "request_permission"];

export async function agyTools(config: StartConfig, driver?: Driver, subagents?: AgySubagents): Promise<CypherTool<any, any>[]> {
  return [
    // `request_permission` only while permission control is on, as on Pi (checked-tools.ts `offeredCheckedTools`).
    ...offeredCheckedTools(permissionControlEnabled(getAgentDir()), AGY_CHECKED_TOOLS),
    ...goalTools({ terminate: false }),
    // Cypher's subagent tool (N5): the shared definition, child chats on the engine (agy-driver/subagents.ts).
    ...(subagents && driver ? subagents.tools(config, driver) : []),
    ...(await descriptorsFrom(config.botToolsModule, "BOT_TOOL_DESCRIPTORS")),
    ...(await descriptorsFrom(config.memoryToolsModule, "MEMORY_TOOL_DESCRIPTORS")),
  ];
}

/** One judge completion on `provider/id` (Pi's model runtime) or `claude-bridge/<id>` (a one-off Claude Code query). */
/**
 * Said when no reviewing model is set up (none configured, or not `provider/id`). It is not an error of
 * a model: returning nothing made every card say "the reviewing model returned an error" on agy, whose
 * fresh installs have no judge (audit A11). The policy reads it as `unavailable:none` (core.ts
 * NO_MODEL_FAILURE) and asks the owner without retrying.
 */
export const NO_REVIEWING_MODEL = "No reviewing model is set up for this chat.";

export function judge(runtime: string, cwd: () => string, model: () => string | undefined) {
  let registry: Promise<any> | undefined;
  return async (system: string, prompt: string, signal: AbortSignal): Promise<string | undefined> => {
    const id = model();
    if (!id) throw new Error(NO_REVIEWING_MODEL);
    const slash = id.indexOf("/");
    if (slash <= 0) throw new Error(`${NO_REVIEWING_MODEL} (${id} is not a provider/model id)`);
    const provider = id.slice(0, slash);
    const modelId = id.slice(slash + 1);
    const request = { systemPrompt: system, messages: [{ role: "user", content: prompt, timestamp: Date.now() }] };
    let stream: any;
    if (provider === CLAUDE_BRIDGE) {
      const { query } = await import("@anthropic-ai/claude-agent-sdk");
      stream = sdkStream(query as never, modelId, request as never, { signal, env: oneOffEnv(), cwd: oneOffDir() });
    } else {
      registry ??= piModelRegistry(runtime, getAgentDir(), cwd());
      const models = await registry;
      const found = models?.find(provider, modelId);
      if (!found) throw new Error(`The reviewing model ${id} is not configured.`);
      stream = models!.stream(found, request as never, { signal, cacheRetention: "none" } as never);
    }
    for await (const _event of stream) {
      // Drained for the result.
    }
    const result = await stream.result();
    if (result.stopReason === "aborted") return undefined;
    if (result.stopReason === "error") throw new Error(result.errorMessage || "The model stopped with an error.");
    return result.content
      .filter((part: { type: string }) => part.type === "text")
      .map((part: { text?: string }) => part.text ?? "")
      .join("");
  };
}

export async function runDriver({ runtime, here }: { runtime: string; here: string }): Promise<void> {
  const write = (frame: object) => process.stdout.write(`${JSON.stringify(frame)}\n`);
  let driver: Driver;
  const subagents = agySubagents({ agentDirs: () => [bundledAgentsDir(), join(getAgentDir(), "agents")], write });
  driver = new Driver({
    write,
    node: process.execPath,
    hookBridge: join(here, "hook-bridge.mjs"),
    mcpBridge: join(here, "mcp-bridge.mjs"),
    tools: (config, self) => agyTools(config, self, subagents),
    permissions(config: StartConfig) {
      const agentDir = getAgentDir();
      return chatPermissions({ agentDir, cwd: config.cwd, enabled: permissionControlEnabled(agentDir) });
    },
    complete: judge(
      runtime,
      () => driver.config?.cwd ?? process.cwd(),
      () => driver.permissions().config.judge.model ?? ((driver.config as { judgeModel?: string } | undefined)?.judgeModel || undefined),
    ),
    agentDir: getAgentDir(),
    chatId: process.env.CYPHER_CHAT_ID || undefined,
    ...(process.env.PI_SUBAGENT_AGENT ? { agent: process.env.PI_SUBAGENT_AGENT } : {}),
    exit: (code) => {
      // The subagents' channel and board end with the chat's driver.
      subagents.closed();
      process.stdout.write("", () => process.exit(code));
    },
  });
  driver.ready();

  // stdin: LF-separated JSON frames; `answer` never waits behind a slow frame, the rest keep their order.
  let buffer = "";
  let chain: Promise<void> = Promise.resolve();
  const dispatch = (line: string) => {
    const text = line.endsWith("\r") ? line.slice(0, -1) : line;
    if (!text.trim()) return;
    let frame: any;
    try {
      frame = JSON.parse(text);
    } catch {
      process.stderr.write(`agy-driver: not JSON: ${text.slice(0, 200)}\n`);
      return;
    }
    // A send mid-turn (a steer) and an interrupt must not wait behind the turn either: only start waits for nothing.
    if (frame?.type === "answer" || frame?.type === "interrupt") void driver.handle(frame);
    else chain = chain.then(() => driver.handle(frame)).catch((error) => process.stderr.write(`agy-driver: ${error?.stack ?? error}\n`));
  };
  process.stdin.setEncoding("utf8");
  process.stdin.on("data", (chunk: string) => {
    buffer += chunk;
    let at: number;
    while ((at = buffer.indexOf("\n")) >= 0) {
      dispatch(buffer.slice(0, at));
      buffer = buffer.slice(at + 1);
    }
  });
  process.stdin.on("end", () => {
    if (buffer) dispatch(buffer);
    chain = chain.then(() => driver.close());
  });
  for (const signal of ["SIGTERM", "SIGINT", "SIGHUP"] as const) process.on(signal, () => void driver.close().finally(() => process.exit(0)));
}
