/**
 * The driver's real dependencies (the Runtime bundle's Agent SDK, zod, Pi's tool factories,
 * the permission library) and its stdio loop. main.mjs installs the module resolution first.
 */
import { existsSync, readFileSync } from "node:fs";
import { mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { createSdkMcpServer, getSessionMessages, query, tool } from "@anthropic-ai/claude-agent-sdk";
import { getAgentDir } from "@earendil-works/pi-coding-agent";
import { z } from "zod";

import { permissionControlEnabled } from "../policy/config.ts";
import { checkedTools } from "../tools/checked-tools.ts";
import type { CypherTool } from "../tools/tool.ts";
import { subagentTool } from "../tools/subagent.ts";
import { askUserTool } from "./ask-user.ts";
import { chatPermissions } from "./claude-host.ts";
import { Driver, judgeModel } from "./driver.ts";
import { piModelRegistry, translationModels } from "./models.ts";
import { ChatTranslation } from "./translation.ts";
import type { StartConfig } from "./driver.ts";

/** What claude-bridge strips from a Claude Code child's env: a parent session's markers (eval/models.mjs). */
const PARENT_SESSION_VARS = ["CLAUDECODE", "CLAUDE_CODE_CHILD_SESSION", "CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_SESSION_ATTENDED", "CLAUDE_PID", "CLAUDE_EFFORT", "TRACEPARENT", "CLAUDE_CODE_INVOKED_SKILLS", "CLAUDE_ENV_FILE", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_AGENT_SDK_VERSION", "CLAUDE_CODE_EXECPATH", "CLAUDE_CODE_SSE_PORT", "CLAUDE_CODE_MESSAGING_SOCKET", "CLAUDE_CODE_MESSAGING_TOKEN"];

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

/** The env of a one-off query() (the judge's, translation's): no parent-session markers, no connectors. */
function oneOffEnv(): Record<string, string | undefined> {
  const env: Record<string, string | undefined> = { ...process.env, ENABLE_CLAUDEAI_MCP_SERVERS: "false", DISABLE_AUTO_COMPACT: "1", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1" };
  for (const name of PARENT_SESSION_VARS) delete env[name];
  return env;
}

/** The working dir of a one-off query(): empty, private, never the chat's. */
function oneOffDir(): string {
  const work = join(tmpdir(), "cypher-claude-judge");
  mkdirSync(work, { recursive: true, mode: 0o700 });
  return work;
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
  let subagents: ReturnType<typeof subagentTool> | undefined;
  const shell = existsSync("/bin/bash") ? "/bin/bash" : "bash";
  driver = new Driver({
    query: query as never,
    sdk: { createSdkMcpServer: createSdkMcpServer as never, tool: tool as never, z },
    write,
    versions: sdkVersions(runtime),
    async tools(config: StartConfig, self: Driver) {
      model = config.model ?? undefined;
      const agentDir = getAgentDir();
      subagents = subagentTool({
        // pi-agent-squad's built-in profiles, then the owner's (crates/engine/src/pi/subagents.rs).
        agentDirs: () => [join(runtime, "npm", "node_modules", "pi-agent-squad", "agents"), join(agentDir, "agents")],
        // This runtime's model as Pi names it (a thinking-only call keeps the parent's model, as on Pi).
        parentModel: () => {
          const model = self.mapper?.initModel ?? config.model;
          return model ? `claude-bridge/${model}` : undefined;
        },
        deliver: (text) => self.deliver(text),
        // The background runs' outbox: the chat's sidecar, read back on resume.
        store: { entries: () => self.chatHost?.transcript() ?? [], append: (type, data) => self.chatHost!.appendEntry(type, data) },
      });
      return [
        ...checkedTools(),
        askUserTool(self.ask, { agentDir }),
        subagents,
        ...(await descriptorsFrom(config.botToolsModule, "BOT_TOOL_DESCRIPTORS")),
        ...(await descriptorsFrom(config.memoryToolsModule, "MEMORY_TOOL_DESCRIPTORS")),
      ];
    },
    permissions(config: StartConfig) {
      const agentDir = getAgentDir();
      return chatPermissions({ agentDir, cwd: config.cwd, enabled: permissionControlEnabled(agentDir) });
    },
    agentDir: getAgentDir(),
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
    started: () => void subagents?.recover(),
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
