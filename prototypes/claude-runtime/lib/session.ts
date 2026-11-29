// Long-lived Claude Agent SDK session driver (streaming input).
// One `query()` per chat; user turns are pushed into an AsyncIterable that never ends
// until close(). Every SDK message is logged to JSONL with wall-clock ms.
import { randomUUID } from "node:crypto";
import { query, type Options, type Query, type SDKMessage, type SDKUserMessage } from "@anthropic-ai/claude-agent-sdk";
import type { JsonlLog } from "./log.ts";
import { WORK_DIR } from "./log.ts";
import { PolicyService } from "./policy.ts";
import { cypherMcp, side } from "./cypher-mcp.ts";

/** Built-ins the target architecture keeps; everything else comes from the Cypher MCP server. */
export const BUILTINS = ["WebSearch", "WebFetch", "Artifact", "Read", "Grep"];
export const MODEL = process.env.RR_MODEL ?? "haiku";

class InputQueue implements AsyncIterable<SDKUserMessage> {
  private items: SDKUserMessage[] = [];
  private wake?: () => void;
  private closed = false;
  push(m: SDKUserMessage) {
    this.items.push(m);
    this.wake?.();
  }
  close() {
    this.closed = true;
    this.wake?.();
  }
  async *[Symbol.asyncIterator]() {
    while (true) {
      while (this.items.length) yield this.items.shift()!;
      if (this.closed) return;
      await new Promise<void>((r) => (this.wake = r));
      this.wake = undefined;
    }
  }
}

export type DriverOpts = {
  log: JsonlLog;
  policy?: PolicyService;
  options?: Partial<Options>;
  mcpTimeoutMs?: number;
  /** Install the PreToolUse hook that calls the policy service (default true). */
  hook?: boolean;
  /** Hook matcher timeout, seconds. */
  hookTimeoutS?: number;
};

export class Session {
  readonly log: JsonlLog;
  readonly policy: PolicyService;
  readonly q: Query;
  readonly messages: { t: number; m: SDKMessage }[] = [];
  sessionId?: string;
  private input = new InputQueue();
  private listeners: ((m: SDKMessage) => void)[] = [];
  done: Promise<void>;
  readonly spawnedAt = Date.now();

  constructor(o: DriverOpts) {
    this.log = o.log;
    this.policy = o.policy ?? new PolicyService(o.log);
    const onSide = (e: unknown) => this.log.write("side", e);
    side.on("event", onSide);
    const options: Options = {
      cwd: WORK_DIR,
      model: MODEL,
      tools: BUILTINS,
      mcpServers: { cypher: cypherMcp(o.log, { cwd: WORK_DIR, timeoutMs: o.mcpTimeoutMs }) },
      settingSources: [],
      includePartialMessages: true,
      canUseTool: this.policy.canUseTool,
      hooks:
        o.hook === false
          ? {}
          : { PreToolUse: [{ hooks: [this.policy.preToolUse], ...(o.hookTimeoutS ? { timeout: o.hookTimeoutS } : {}) }] },
      stderr: (d) => this.log.write("stderr", { d }),
      // settingSources: [] keeps ~/.claude settings/CLAUDE.md/hooks out, but claude.ai cloud
      // connectors ("claude.ai Claude Docs") still load from the OAuth account: turn them off
      // with both the env gate and the settings key.
      settings: { disableClaudeAiConnectors: true, enableArtifact: true },
      ...o.options,
      env: {
        ...process.env,
        CLAUDE_AGENT_SDK_CLIENT_APP: "cypher-runtime-prototype/0.0.1",
        ENABLE_CLAUDEAI_MCP_SERVERS: "false",
        ...(o.options?.env ?? {}),
      },
    };
    this.log.write("driver.options", {
      ...options,
      mcpServers: Object.keys(options.mcpServers ?? {}),
      canUseTool: !!options.canUseTool,
      hooks: Object.keys(options.hooks ?? {}),
      env: Object.fromEntries(Object.entries(options.env ?? {}).filter(([k]) => /^(CLAUDE|MCP|ENABLE|ANTHROPIC_MODEL)/.test(k) && !/TOKEN|KEY/.test(k))),
      stderr: undefined,
    });
    this.q = query({ prompt: this.input, options });
    this.done = this.pump();
  }

  private async pump() {
    try {
      for await (const m of this.q) {
        const t = Date.now();
        this.messages.push({ t, m });
        if ((m as any).session_id) this.sessionId = (m as any).session_id;
        this.log.write(`sdk.${m.type}${(m as any).subtype ? "." + (m as any).subtype : ""}`, m);
        for (const l of [...this.listeners]) l(m);
      }
      this.log.write("driver.stream_end");
    } catch (e) {
      this.log.write("driver.stream_error", { error: String(e), stack: (e as Error).stack });
    }
  }

  /** Send a user turn. Returns the uuid we stamped on it. */
  send(text: string, extra: Partial<SDKUserMessage> = {}): string {
    const uuid = (extra.uuid as string) ?? randomUUID();
    const m: SDKUserMessage = {
      type: "user",
      message: { role: "user", content: text },
      parent_tool_use_id: null,
      uuid: uuid as any,
      ...extra,
    };
    this.log.write("driver.send", m);
    this.input.push(m);
    return uuid;
  }

  /** Resolve with the first message matching `pred` (seen from now on). */
  waitFor(pred: (m: SDKMessage) => boolean, timeoutMs = 120_000): Promise<SDKMessage> {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.listeners = this.listeners.filter((x) => x !== l);
        reject(new Error(`waitFor timeout ${timeoutMs}ms`));
      }, timeoutMs);
      const l = (m: SDKMessage) => {
        if (pred(m)) {
          clearTimeout(timer);
          this.listeners = this.listeners.filter((x) => x !== l);
          resolve(m);
        }
      };
      this.listeners.push(l);
    });
  }
  waitResult(timeoutMs = 180_000) {
    return this.waitFor((m) => m.type === "result", timeoutMs) as Promise<any>;
  }
  /** Send and wait for this turn's result. */
  async turn(text: string, timeoutMs = 180_000, extra: Partial<SDKUserMessage> = {}) {
    const r = this.waitResult(timeoutMs);
    const uuid = this.send(text, extra);
    return { uuid, result: await r };
  }

  close() {
    this.input.close();
    this.q.close();
  }
}

/** Text of the last assistant message(s) since index `from`. */
export function assistantText(s: Session, from = 0): string {
  return s.messages
    .slice(from)
    .filter((x) => x.m.type === "assistant")
    .flatMap((x) => ((x.m as any).message.content as any[]).filter((c) => c.type === "text").map((c) => c.text))
    .join("\n");
}
