/**
 * The models a Claude chat's translation can call (docs/design/runtimes.md §7.1): the module's
 * `TranslationModels` (features/translation.ts), as `ctx.modelRegistry` is on Pi.
 *
 * - `claude-bridge/<model>` (the wire name of a Claude-subscription model) runs as a one-off,
 *   tool-less `query()` on the owner's Claude Code login, as the judge's completion does
 *   (runtime.ts `judge`); the route is shared with Pi's helpers (features/claude-one-off.ts).
 *   Its text deltas arrive as Pi's `text_delta` events (`includePartialMessages`), so an
 *   answer's translation streams as on Pi.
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

import type { TranslationModels } from "../features/translation.ts";

export { CLAUDE_BRIDGE, SDK_API, sdkStream, translationModels } from "../features/claude-one-off.ts";
export type { OneOffQuery } from "../features/claude-one-off.ts";

/**
 * Bundled packages whose extensions register a Pi provider, and the agent-dir file that has to
 * exist before loading one is worth it (provider-service.mjs: `OAUTH_PROVIDERS[].extension`,
 * and the NewAPI plugin's `extension-settings/provider-newapi.json`).
 */
export const PROVIDER_PACKAGES: ReadonlyArray<{ name: string; needs?: string }> = [
  { name: "pi-provider-newapi", needs: "extension-settings/provider-newapi.json" },
  { name: "@buyong/pi-devin" },
];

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
