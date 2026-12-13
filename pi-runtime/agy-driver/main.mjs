// The Antigravity runtime's driver entry point: `node <runtime>/agy-driver/main.mjs` (no
// arguments; the wire is protocol/vectors/agent-events-v1.json plus docs/design/antigravity.md
// §4's additions). One per chat (start/send/…), or short-lived (listModels, signIn, signOut).
//
// As claude-driver/main.mjs: the Runtime bundle's own Node runs the TypeScript modules as they
// are, and bare imports resolve from the bundle's npm tree (`<runtime>/npm/node_modules`). In
// the source tree, CYPHER_PI_RUNTIME_STAGE names the staged Runtime whose npm tree to use.
import { existsSync } from "node:fs";
import { registerHooks } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const runtime = process.env.CYPHER_PI_RUNTIME_STAGE || dirname(here);
const fromBundle = pathToFileURL(join(runtime, "npm", "package.json")).href;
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

// Landstrip (the policy's sandbox status) is found through Pi's package dir: this Runtime's, always.
process.env.PI_PACKAGE_DIR = join(runtime, "pi");

// Diagnostics, default off: CYPHER_AGY_DRIVER_LOG=<file> appends every stderr line of this driver
// (its `policy: …` and `trace: …` lines) to that file, pid-tagged, while the engine keeps only a tail.
if (process.env.CYPHER_AGY_DRIVER_LOG) {
  const { appendFileSync } = await import("node:fs");
  const sink = process.env.CYPHER_AGY_DRIVER_LOG;
  const write = process.stderr.write.bind(process.stderr);
  process.stderr.write = (chunk, ...rest) => {
    try {
      appendFileSync(sink, `${new Date().toISOString()} ${process.pid} ${String(chunk)}`);
    } catch {
      // A diagnostics file that cannot be written never stops the driver.
    }
    return write(chunk, ...rest);
  };
}

const { runDriver } = await import("./runtime.ts");
await runDriver({ runtime, here });
