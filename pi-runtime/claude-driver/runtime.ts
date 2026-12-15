/**
 * The driver's real dependencies (the Runtime bundle's Agent SDK, zod, Pi's tool factories,
 * the permission library) and its stdio loop. main.mjs installs the module resolution first.
 */
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { createSdkMcpServer, getSessionMessages, query, tool } from "@anthropic-ai/claude-agent-sdk";
import { CodemodeSandbox, parseCodemodeSource, renderToolSample, toCodemodeIdentifier } from "@earendil-works/pi-codemode";
import { getAgentDir, loadProjectContextFiles } from "@earendil-works/pi-coding-agent";
import { z } from "zod";

import { permissionControlEnabled } from "../policy/config.ts";
import { askUserTool } from "../tools/ask-user.ts";
import { offeredCheckedTools } from "../tools/checked-tools.ts";
import { goalTools } from "../tools/goal.ts";
import type { CypherTool } from "../tools/tool.ts";
import { bundledAgentsDir } from "../tools/subagent.ts";
import { chatModes } from "./chat-modes.ts";
import { chatPermissions } from "./claude-host.ts";
import { Driver, judgeModel } from "./driver.ts";
import { oneOffDir, oneOffEnv } from "../features/claude-one-off.ts";
import { piModelRegistry, translationModels } from "./models.ts";
import { claudeSubagents } from "./subagents.ts";
import { ChatTranslation } from "./translation.ts";
import type { StartConfig } from "./driver.ts";

function sdkVersions(runtime: string): { sdk: string; cli: string } {
  for (const root of [join(runtime, "npm", "node_modules"), join(runtime, "node_modules")]) {
    const path = join(root, "@anthropic-ai", "claude-agent-sdk", "package.json");
    if (!existsSync(path)) continue;
    const manifest = JSON.parse(readFileSync(path, "utf8"));
    return { sdk: String(manifest.version ?? ""), cli: String(manifest.claudeCodeVersion ?? "") };
  }
  return { sdk: "", cli: "" };
}

/** Descriptors an app-shipped file exports (`BOT_TOOL_DESCRIPTORS`, `MEMORY_TOOL_DESCRIPTORS`, §6.1). */
async function descriptorsFrom(module: string | null | undefined, name: string): Promise<CypherTool<any, any>[]> {
  if (!module) return [];
  const loaded = await import(pathToFileURL(module).href);
  const list = loaded[name];
  if (!Array.isArray(list)) throw new Error(`${module} exports no ${name}`);
  return list;
}

/** How long a start waits for Pi's model runtime (translation through a Pi provider). */
const REGISTRY_WAIT_MS = 10_000;

/** The judge's completion: a one-off tool-less query() (eval/models.mjs `liveModel`). */
function judge(model: () => string | undefined) {
  return async (system: string, prompt: string, signal: AbortSignal): Promise<string | undefined> => {
    const env = oneOffEnv();
    const work = oneOffDir();
    const run = query({
      prompt,
      options: { cwd: work, env, tools: [], strictMcpConfig: true, settingSources: [], persistSession: false, systemPrompt: system, maxTurns: 1, thinking: { type: "disabled" }, settings: { disableClaudeAiConnectors: true }, ...(model() ? { model: model() } : {}) } as never,
    });
    const onAbort = () => {
      void run.interrupt?.().catch(() => {});
      try {
        run.close?.();
      } catch {}
    };
    if (signal.aborted) onAbort();
    else signal.addEventListener("abort", onAbort, { once: true });
    let assistant = "";
    let final = "";
    let error: string | undefined;
    try {
      for await (const message of run as AsyncIterable<any>) {
        if (message.type === "assistant") for (const block of message.message?.content ?? []) if (block.type === "text") assistant += block.text;
        if (message.type === "result") {
          if (message.subtype === "success" && !message.is_error) final = message.result || assistant;
          else error = message.result || message.subtype;
        }
      }
    } finally {
      signal.removeEventListener("abort", onAbort);
    }
    if (signal.aborted) return undefined;
    const text = final || assistant;
    if (error || !text.trim()) throw new Error(`The model stopped with an error: ${error ?? "no text"}`);
    return text;
  };
}

export async function runDriver({ runtime }: { runtime: string }): Promise<void> {
  let driver: Driver;
  const write = (frame: object) => process.stdout.write(`${JSON.stringify(frame)}\n`);
  let model: string | undefined;
  // Subagents (claude-driver/subagents.ts): a parent's tool, channel, board, outbox, delegation
  // section and commands; a child's messaging tools (a child delegates no further, as on Pi).
  // The Runtime's built-in profiles, then the owner's (crates/engine/src/pi/subagents.rs).
  const subagents = claudeSubagents({ agentDirs: () => [bundledAgentsDir(), join(getAgentDir(), "agents")], write });
  const shell = existsSync("/bin/bash") ? "/bin/bash" : "bash";
  // The prompt blocks, `/explain` and `/scripts` (docs/design/commands.md §1.2); the context files by
  // Pi's own loader, which this Runtime patches to the cwd and the agent dir (never an ancestor).
  const modes = chatModes({ contextFiles: (cwd) => loadProjectContextFiles({ cwd, agentDir: getAgentDir() }) });
  driver = new Driver({
    query: query as never,
    sdk: { createSdkMcpServer: createSdkMcpServer as never, tool: tool as never, z },
    write,
    versions: sdkVersions(runtime),
    async tools(config: StartConfig, self: Driver) {
      model = config.model ?? undefined;
      return [
        // `request_permission` only while permission control is on, as on Pi (checked-tools.ts `offeredCheckedTools`).
        ...offeredCheckedTools(permissionControlEnabled(getAgentDir())),
        // ask_user (commands.md §4): the one definition; its dialogs come from the chat (claude-host.ts `dialogUi`).
        askUserTool(),
        // The goal tools of Cypher's `/goal` (commands.md §3.4); MCP cannot end the turn.
        ...goalTools({ terminate: false }),
        ...subagents.tools(config, self),
        ...(await descriptorsFrom(config.botToolsModule, "BOT_TOOL_DESCRIPTORS")),
        ...(await descriptorsFrom(config.memoryToolsModule, "MEMORY_TOOL_DESCRIPTORS")),
      ];
    },
    permissions(config: StartConfig) {
      const agentDir = getAgentDir();
      return chatPermissions({ agentDir, cwd: config.cwd, enabled: permissionControlEnabled(agentDir) });
    },
    agentDir: getAgentDir(),
    // The engine names the chat (spawn.rs `CYPHER_CHAT_ID`): its staged sidecar before a session exists.
    chatId: process.env.CYPHER_CHAT_ID || undefined,
    // Translation (§7.1): settings from the agent dir's translation.json, as on Pi; the
    // translation model through the SDK (claude-bridge) or Pi's model runtime (models.ts).
    async translation(self: Driver) {
      const cwd = self.config!.cwd;
      // Built once per driver; a slow build does not hold the start past REGISTRY_WAIT_MS (the
      // registry is used as soon as it is there).
      let registry: Awaited<ReturnType<typeof piModelRegistry>>;
      const built = piModelRegistry(runtime, getAgentDir(), cwd).then(
        (made) => void (registry = made),
        (error) => void process.stderr.write(`claude-driver: Pi's model runtime is unavailable for translation: ${String(error)}\n`),
      );
      await Promise.race([built, new Promise((resolve) => setTimeout(resolve, REGISTRY_WAIT_MS).unref())]);
      return new ChatTranslation({
        model: () => self.config?.model ?? undefined,
        sessionId: () => self.mapper?.sessionId ?? self.config?.resume ?? undefined,
        event: (event) => write({ type: "event", event }),
        appendEntry: (type, data) => self.chatHost!.appendEntry(type, data),
        models: translationModels({ query: query as never, registry: () => registry, env: oneOffEnv, cwd: oneOffDir }),
      });
    },
    // A resumed chat's background subagents that finished (or kept running) after its last driver closed,
    // delivered after the first prompt.
    started: subagents.started,
    // The delegation section (the guard, or the orchestrator prompt after `/orchestrate on`), as on Pi; none in a child.
    promptSection: subagents.promptSection,
    // A delegation, explainer or scripts change after the start, told the model ahead of its next message.
    note: (self) => [subagents.note(self), modes.note(self)].filter(Boolean).join("\n\n") || undefined,
    modes,
    // Scripts: Cypher's codemode tool over pi-codemode's sandbox (tools/codemode.ts).
    codemode: { CodemodeSandbox: CodemodeSandbox as never, parseCodemodeSource, renderToolSample: renderToolSample as never, toCodemodeIdentifier },
    // `/orchestrate`, `/subagents`, `/subagent-status`, `/subagent-retry`, as Pi answers them.
    command: subagents.command,
    closed: subagents.closed,
    complete: (system, prompt, signal) => judge(() => judgeModel(driver.permissions().config.judge.model) ?? model)(system, prompt, signal),
    shell: () => ({ shell }),
    history: (sessionId) => getSessionMessages(sessionId, {}),
    exit: (code) => {
      // Let stdout drain first.
      process.stdout.write("", () => process.exit(code));
    },
  });
  driver.ready();

  // stdin: LF-separated JSON frames (never split on U+2028/U+2029; a trailing \r tolerated).
  let buffer = "";
  let chain: Promise<void> = Promise.resolve();
  const dispatch = (line: string) => {
    const text = line.endsWith("\r") ? line.slice(0, -1) : line;
    if (!text.trim()) return;
    let frame: unknown;
    try {
      frame = JSON.parse(text);
    } catch {
      process.stderr.write(`claude-driver: not JSON: ${text.slice(0, 200)}\n`);
      return;
    }
    // `answer` must never wait behind a slow frame; the rest keep their order.
    if ((frame as { type?: string })?.type === "answer") void driver.handle(frame);
    else chain = chain.then(() => driver.handle(frame)).catch((error) => process.stderr.write(`claude-driver: ${error?.stack ?? error}\n`));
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
  for (const signal of ["SIGTERM", "SIGINT", "SIGHUP"] as const) {
    process.on(signal, () => {
      driver.groups.reapAll();
      process.exit(0);
    });
  }
}
