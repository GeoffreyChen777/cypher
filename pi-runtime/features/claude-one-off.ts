/**
 * One-off Claude Code completions (docs/design/runtimes.md §7.1, §15.14): a helper model set to a
 * Claude-subscription model (`claude-bridge/<id>`, the subscription's wire name) runs as a one-off,
 * tool-less `query()` of the bundle's Agent SDK on the owner's Claude Code login. The Claude
 * driver's translation and judge use it (claude-driver/models.ts, runtime.ts); so do Pi's
 * translation and permission judge (extensions/cypher-translation.ts, cypher-permissions.ts),
 * which reached that model through pi-claude-bridge until phase 4b deleted it.
 *
 * - `translationModels` is a `TranslationModels` (as `ctx.modelRegistry` is on Pi) that answers
 *   `claude-bridge/<id>` itself and hands every other model to a registry.
 * - `sdkStream` is such a query as Pi's `AssistantMessageEventStream`.
 * - `lazyQuery` loads the SDK on first use, from the bundle's npm tree (Pi's extensions do not
 *   resolve the bundle's packages themselves); `oneOffEnv` / `oneOffDir` are a query's env (no
 *   parent-session markers, no claude.ai connectors) and working dir (private, never a chat's).
 */
import { existsSync, mkdirSync, realpathSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { pathToFileURL } from "node:url";

import type { TranslationModel, TranslationModels, TranslationStream } from "./translation.ts";
import { sessionEnv } from "../session-context.ts";

/** The Claude subscription's provider id on the wire (cypher-proto `CLAUDE_SUBSCRIPTION_PROVIDER`). */
export const CLAUDE_BRIDGE = "claude-bridge";
/** The `api` of a model this module runs through the Agent SDK. */
export const SDK_API = "claude-agent-sdk";

/** What the SDK route needs: a one-off `query()` (the SDK's, or a test's). */
export type OneOffQuery = (args: { prompt: string; options: Record<string, unknown> }) => AsyncIterable<any> & { interrupt?(): Promise<unknown>; close?(): void };

/** A text-only Pi `AssistantMessage` content. */
const content = (text: string) => [{ type: "text", text }];

/**
 * A `query()` as Pi's `AssistantMessageEventStream`: `text_delta` events whose `partial` is the
 * text so far, then `result()` (`stopReason` "stop" or "error" with `errorMessage`).
 */
export function sdkStream(
  query: OneOffQuery,
  model: string,
  request: { systemPrompt: string; messages: Array<{ content: string }> },
  options: { signal?: AbortSignal; env?: Record<string, string | undefined>; cwd?: string },
): TranslationStream {
  let text = "";
  let outcome: { stopReason: string; errorMessage?: string; content: unknown } | undefined;
  const run = query({
    prompt: request.messages.map((message) => message.content).join("\n\n"),
    options: {
      ...(options.cwd ? { cwd: options.cwd } : {}),
      ...(options.env ? { env: options.env } : {}),
      model,
      tools: [],
      strictMcpConfig: true,
      settingSources: [],
      persistSession: false,
      systemPrompt: request.systemPrompt,
      maxTurns: 1,
      // A mechanical rewrite: no thinking (noThinkingOptions' rule for the Anthropic family).
      thinking: { type: "disabled" },
      includePartialMessages: true,
      settings: { disableClaudeAiConnectors: true },
    },
  });
  const onAbort = () => {
    void run.interrupt?.().catch(() => {});
    try {
      run.close?.();
    } catch {}
  };
  async function* events() {
    if (options.signal?.aborted) onAbort();
    else options.signal?.addEventListener("abort", onAbort, { once: true });
    let assistant = "";
    try {
      for await (const message of run) {
        if (message?.type === "stream_event" && message.event?.type === "content_block_delta" && message.event.delta?.type === "text_delta") {
          text += message.event.delta.text ?? "";
          yield { type: "text_delta", partial: { content: content(text) } };
        } else if (message?.type === "assistant") {
          for (const block of message.message?.content ?? []) if (block?.type === "text") assistant += block.text;
        } else if (message?.type === "result") {
          if (message.subtype === "success" && !message.is_error) {
            const final = typeof message.result === "string" && message.result ? message.result : assistant || text;
            outcome = { stopReason: "stop", content: content(final) };
          } else {
            outcome = { stopReason: "error", errorMessage: (typeof message.result === "string" && message.result) || message.subtype || "the request failed", content: [] };
          }
        }
      }
    } finally {
      options.signal?.removeEventListener("abort", onAbort);
    }
    if (options.signal?.aborted) throw new Error("aborted");
    outcome ??= { stopReason: "error", errorMessage: "Claude Code ended without a result", content: [] };
  }
  const iterator = events();
  let drained: Promise<void> | undefined;
  return {
    [Symbol.asyncIterator]: () => iterator,
    async result() {
      // Pi's stream resolves its result whether or not it was iterated.
      drained ??= (async () => {
        for await (const _ of { [Symbol.asyncIterator]: () => iterator }) {
          // drain
        }
      })();
      if (!outcome) await drained;
      return outcome!;
    },
  };
}

/**
 * The chat's translation models: claude-bridge through the SDK, the rest through `registry`
 * (undefined: Pi's model runtime could not be built, so only claude-bridge is reachable).
 */
export function translationModels(deps: { query: OneOffQuery; registry?: () => TranslationModels | undefined; env?: () => Record<string, string | undefined>; cwd?: () => string }): TranslationModels {
  return {
    find(provider, modelId) {
      if (provider === CLAUDE_BRIDGE) return modelId ? ({ provider, id: modelId, api: SDK_API, reasoning: false } as unknown as TranslationModel) : undefined;
      return deps.registry?.()?.find(provider, modelId);
    },
    stream(model, request, options) {
      if ((model as { api?: string }).api === SDK_API) {
        return sdkStream(deps.query, (model as { id: string }).id, request, { signal: options.signal as AbortSignal | undefined, env: deps.env?.(), cwd: deps.cwd?.() });
      }
      const registry = deps.registry?.();
      if (!registry) throw new Error(`${(model as { provider?: string }).provider}'s models are not reachable from a Claude chat`);
      return registry.stream(model, request, options);
    },
  };
}

/** What a Claude Code child must not inherit from a parent session (eval/models.mjs). */
export const PARENT_SESSION_VARS = ["CLAUDECODE", "CLAUDE_CODE_CHILD_SESSION", "CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_SESSION_ATTENDED", "CLAUDE_PID", "CLAUDE_EFFORT", "TRACEPARENT", "CLAUDE_CODE_INVOKED_SKILLS", "CLAUDE_ENV_FILE", "CLAUDE_CODE_ENTRYPOINT", "CLAUDE_AGENT_SDK_VERSION", "CLAUDE_CODE_EXECPATH", "CLAUDE_CODE_SSE_PORT", "CLAUDE_CODE_MESSAGING_SOCKET", "CLAUDE_CODE_MESSAGING_TOKEN"];

/** The env of a one-off query(): no parent-session markers, no connectors. */
export function oneOffEnv(): Record<string, string | undefined> {
  const env: Record<string, string | undefined> = { ...process.env, ENABLE_CLAUDEAI_MCP_SERVERS: "false", DISABLE_AUTO_COMPACT: "1", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1" };
  for (const name of PARENT_SESSION_VARS) delete env[name];
  return env;
}

/** The working dir of a one-off query(): empty, private, never the chat's. */
export function oneOffDir(): string {
  const work = join(tmpdir(), "cypher-claude-judge");
  mkdirSync(work, { recursive: true, mode: 0o700 });
  return work;
}

/**
 * The bundle's Agent SDK entry: under `CYPHER_PI_RUNTIME_STAGE` (tests, the source tree), else
 * beside Pi in the npm tree `PI_PACKAGE_DIR` points into (`<runtime>/pi` →
 * `npm/node_modules/@earendil-works/pi-coding-agent`).
 */
export function agentSdkEntry(env: Record<string, string | undefined> = sessionEnv()): string | undefined {
  const candidates: string[] = [];
  if (env.CYPHER_PI_RUNTIME_STAGE) candidates.push(join(env.CYPHER_PI_RUNTIME_STAGE, "npm", "node_modules"));
  if (env.PI_PACKAGE_DIR) {
    try {
      candidates.push(dirname(dirname(realpathSync(env.PI_PACKAGE_DIR))));
    } catch {
      // No Pi package there: nothing to find beside it.
    }
  }
  for (const root of candidates) {
    const entry = join(root, "@anthropic-ai", "claude-agent-sdk", "sdk.mjs");
    if (existsSync(entry)) return entry;
  }
  return undefined;
}

/** The SDK's `query`, imported from `agentSdkEntry()`. */
export async function loadAgentSdkQuery(): Promise<OneOffQuery> {
  const entry = agentSdkEntry();
  if (!entry) throw new Error("the Claude Agent SDK is not in this Runtime");
  const sdk = await import(pathToFileURL(entry).href);
  if (typeof sdk.query !== "function") throw new Error("the Claude Agent SDK exports no query()");
  return sdk.query as OneOffQuery;
}

/** A `OneOffQuery` whose SDK is loaded on its first call (`load`, once). */
export function lazyQuery(load: () => Promise<OneOffQuery> = loadAgentSdkQuery): OneOffQuery {
  let loaded: Promise<OneOffQuery> | undefined;
  return (args) => {
    loaded ??= load();
    let run: ReturnType<OneOffQuery> | undefined;
    let closed = false;
    const ready = loaded.then((query) => {
      run = query(args);
      if (closed) run.close?.();
      return run;
    });
    return {
      async *[Symbol.asyncIterator]() {
        yield* await ready;
      },
      async interrupt() {
        return (await ready).interrupt?.();
      },
      close() {
        closed = true;
        run?.close?.();
      },
    };
  };
}

let shared: OneOffQuery | undefined;

/** The helper models a Pi chat reaches: `claude-bridge/<id>` through the SDK, the rest through `registry`. */
export function piHelperModels(registry: () => TranslationModels | undefined, query?: OneOffQuery): TranslationModels {
  return translationModels({ query: query ?? (shared ??= lazyQuery()), registry, env: oneOffEnv, cwd: oneOffDir });
}
