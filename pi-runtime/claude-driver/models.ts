/**
 * The models a Claude chat's translation can call (docs/design/runtimes.md §7.1): the module's
 * `TranslationModels` (features/translation.ts), as `ctx.modelRegistry` is on Pi.
 *
 * - `claude-bridge/<model>` (Pi's name for a Claude-subscription model) runs as a one-off,
 *   tool-less `query()` on the owner's Claude Code login, as the judge's completion does
 *   (runtime.ts `judge`): no other auth exists for it on this runtime, and it is how Pi's
 *   claude-bridge provider reaches it too. Its text deltas arrive as Pi's `text_delta` events
 *   (`includePartialMessages`), so an answer's translation streams as on Pi.
 * - Any other `provider/model` goes through Pi's own model runtime, built from the same files a
 *   Pi session reads in the agent dir: `auth.json` (API keys and OAuth tokens that the
 *   provider settings and `/login` write, cypher-provider-auth.ts), `models.json` (custom
 *   providers) and `models-store.json` (catalogues fetched earlier). Providers that a bundled
 *   Pi package registers from an extension (the NewAPI gateways, Devin) are registered by
 *   loading only that package through Pi's extension loader, as provider-service.mjs does:
 *   only their provider registrations are used.
 */
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

import type { TranslationModel, TranslationModels, TranslationStream } from "../features/translation.ts";

export const CLAUDE_BRIDGE = "claude-bridge";
/** The `api` of a model this adapter runs through the Agent SDK. */
export const SDK_API = "claude-agent-sdk";

/**
 * Bundled packages whose extensions register a Pi provider, and the agent-dir file that has to
 * exist before loading one is worth it (provider-service.mjs: `OAUTH_PROVIDERS[].extension`,
 * and the NewAPI plugin's `extension-settings/provider-newapi.json`).
 */
export const PROVIDER_PACKAGES: ReadonlyArray<{ name: string; needs?: string }> = [
  { name: "pi-provider-newapi", needs: "extension-settings/provider-newapi.json" },
  { name: "@buyong/pi-devin" },
];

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

/** Pi's `ModelRegistry` over the agent dir's files, with the bundled provider packages registered. */
export async function piModelRegistry(runtime: string, agentDir: string, cwd: string): Promise<TranslationModels | undefined> {
  const core = join(runtime, "pi", "dist", "core");
  const load = (file: string) => import(pathToFileURL(join(core, file)).href);
  const [{ ModelRuntime }, { AuthStorage }, { ModelRegistry }] = await Promise.all([load("model-runtime.js"), load("auth-storage.js"), load("model-registry.js")]);
  const modelRuntime = await ModelRuntime.create({
    credentials: AuthStorage.create(join(agentDir, "auth.json")),
    modelsPath: join(agentDir, "models.json"),
    modelsStorePath: join(agentDir, "models-store.json"),
    refreshOnCreate: false,
  });
  // Every registration below starts a refresh of its own and does not wait for it
  // (`void this.refresh({allowNetwork:false})` in Pi 1.5.2.6's ModelRuntime). A refresh first
  // rebuilds every provider with an empty catalogue (`rebuildProviders`, which publishes that
  // snapshot) and restores the stored catalogues only once its read of models-store.json
  // resolves, so one still running after ours had finished left a just-registered NewAPI
  // gateway without models: `find` came back empty in about half the runs. They are collected
  // here and waited for before the last refresh, which then runs alone.
  const running = new Set<Promise<unknown>>();
  const refresh = modelRuntime.refresh;
  modelRuntime.refresh = function (this: unknown, ...args: unknown[]) {
    const pending = refresh.apply(this, args);
    running.add(Promise.resolve(pending).catch(() => undefined));
    return pending;
  };
  let loader: any;
  try {
    loader = await load("extensions/loader.js");
  } catch {
    loader = undefined;
  }
  for (const pkg of PROVIDER_PACKAGES) {
    if (!loader || (pkg.needs && !existsSync(join(agentDir, pkg.needs)))) continue;
    try {
      const root = join(runtime, "npm", "node_modules", pkg.name);
      const manifest = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));
      const entries = (manifest?.pi?.extensions ?? []).filter((entry: unknown) => typeof entry === "string").map((entry: string) => join(root, entry));
      if (!entries.length) continue;
      const loaded = await loader.loadExtensions(entries, cwd);
      for (const { name, config } of loaded.runtime.pendingProviderRegistrations ?? []) {
        if (!modelRuntime.getProvider(name)) modelRuntime.registerProvider(name, config);
      }
      for (const { provider } of loaded.runtime.pendingNativeProviderRegistrations ?? []) {
        if (provider?.id && !modelRuntime.getProvider(provider.id)) modelRuntime.registerNativeProvider(provider);
      }
    } catch (error) {
      process.stderr.write(`claude-driver: ${pkg.name}'s provider could not be registered: ${String(error)}\n`);
    }
  }
  // As a Pi session's services do once its extensions have registered: the stored catalogues
  // (models-store.json) of the providers registered above, without the network.
  delete modelRuntime.refresh;
  await Promise.all(running);
  try {
    await modelRuntime.refresh({ allowNetwork: false });
  } catch (error) {
    process.stderr.write(`claude-driver: the stored model catalogues could not be read: ${String(error)}\n`);
  }
  return new ModelRegistry(modelRuntime) as TranslationModels;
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
