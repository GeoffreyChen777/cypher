// The Claude runtime's driver entry point: `node <runtime>/claude-driver/main.mjs` (no
// arguments; the wire is protocol/vectors/agent-events-v1.json, docs/design/runtimes.md §2).
//
// The Runtime bundle's own Node (24, type stripping on) runs the driver's TypeScript modules
// as they are. Bare imports (the Agent SDK, zod, Pi's tool factories, typebox) resolve from
// the bundle's npm tree (`<runtime>/npm/node_modules`), whatever imports them: the driver,
// `policy/`, `tools/`, and the app-shipped bot/memory descriptor files the engine writes
// elsewhere. In the source tree (`pi-runtime/claude-driver/`), CYPHER_PI_RUNTIME_STAGE names
// the staged Runtime whose npm tree to use.
import { existsSync } from "node:fs";
import { registerHooks } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const runtime = process.env.CYPHER_PI_RUNTIME_STAGE || dirname(here);
const npmRoot = join(runtime, "npm");
const fromBundle = pathToFileURL(join(npmRoot, "package.json")).href;
const piEntry = join(runtime, "pi", "dist", "index.js");

registerHooks({
  resolve(specifier, context, next) {
    if (specifier === "@earendil-works/pi-coding-agent" && existsSync(piEntry)) return { url: pathToFileURL(piEntry).href, shortCircuit: true };
    try {
      return next(specifier, context);
    } catch (error) {
      if (error?.code !== "ERR_MODULE_NOT_FOUND" || specifier.startsWith(".") || specifier.startsWith("/") || specifier.includes(":")) throw error;
      return next(specifier, { ...context, parentURL: fromBundle });
    }
  },
});

// Landstrip (the policy's sandbox runner) is found through Pi's package dir: this Runtime's, always.
process.env.PI_PACKAGE_DIR = join(runtime, "pi");

const { runDriver } = await import("./runtime.ts");
await runDriver({ runtime });
