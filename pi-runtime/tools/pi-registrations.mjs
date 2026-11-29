// What Pi receives from Cypher's tool extensions: every `registerTool`
// definition (name, label, description, parameters as JSON, prompt snippet
// and guidelines, every other field), plus the commands and event handlers
// each extension registers. Loaded through the staged Pi's own extension
// loader, so the definitions are exactly what a Pi session reads.
//
// Shared tool module (docs/design/runtimes.md §6.1): the schemas, names,
// descriptions and prompt text the model sees must stay byte-identical across
// the move into `pi-runtime/tools/`. pi-registrations.staged.test.mjs compares
// this snapshot with the one taken from the tree before the move
// (fixtures/pi-registrations-4e75fcf9.json).
//
//   <stage>/bin/node pi-registrations.mjs <stage> <pi-runtime dir> <harness pi dir> <out.json>
// writes the snapshot for the extensions in those two source directories.
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

/** The extensions whose tools the model sees, with the environment each needs to register them. */
export function extensionsOf(piRuntimeDir, harnessPiDir) {
  return [
    { id: "cypher-permissions", path: join(piRuntimeDir, "extensions", "cypher-permissions.ts"), env: {} },
    { id: "bot-tools", path: join(harnessPiDir, "bot-tools.ts"), env: { CYPHER_BOT_ID: "bot-snapshot" } },
    { id: "memory", path: join(harnessPiDir, "memory.ts"), env: { CYPHER_MEMORY: "1", CYPHER_CHAT_ID: "chat-snapshot" } },
  ];
}

const hash = (text) => createHash("sha256").update(text).digest("hex").slice(0, 16);

/** One definition as data: functions by the hash of their source (`execute` by presence only: it is the adapter). */
function describe(definition) {
  const out = {};
  for (const key of Object.keys(definition).sort()) {
    const value = definition[key];
    if (typeof value === "function") out[key] = key === "execute" ? "[function]" : `[function ${hash(value.toString())}]`;
    else out[key] = JSON.parse(JSON.stringify(value ?? null));
  }
  // The exact bytes the model is sent for the schema.
  out["parameters#json"] = JSON.stringify(definition.parameters);
  return out;
}

/**
 * Load each extension through the stage's Pi loader in a fresh agent
 * directory (permission control on) and return what it registered.
 */
export async function snapshot(stage, piRuntimeDir, harnessPiDir) {
  const loader = await import(pathToFileURL(join(stage, "pi", "dist", "core", "extensions", "loader.js")).href);
  const scratch = mkdtempSync(join(tmpdir(), "cypher-pi-registrations-"));
  const saved = { ...process.env };
  try {
    const agentDir = join(scratch, "agent");
    mkdirSync(agentDir, { recursive: true });
    writeFileSync(join(agentDir, "permissions.json"), JSON.stringify({ enabled: true }));
    const result = {};
    for (const extension of extensionsOf(piRuntimeDir, harnessPiDir)) {
      // Only what each extension is given: none of a Cypher chat's own environment (this may run inside one).
      for (const key of Object.keys(process.env)) if (key.startsWith("CYPHER_") && key !== "CYPHER_PI_RUNTIME_STAGE") delete process.env[key];
      Object.assign(process.env, { PI_CODING_AGENT_DIR: agentDir, ...extension.env });
      const loaded = await loader.loadExtensions([extension.path], scratch);
      if (loaded.errors.length) throw new Error(`${extension.id}: ${loaded.errors.map((error) => error.error).join("; ")}`);
      const [ext] = loaded.extensions;
      result[extension.id] = {
        tools: [...ext.tools.values()].map(({ definition }) => describe(definition)),
        commands: [...ext.commands.entries()].map(([name, command]) => ({ name, description: command.description ?? null })),
        handlers: Object.fromEntries([...ext.handlers.entries()].map(([event, list]) => [event, list.length]).sort()),
      };
    }
    return result;
  } finally {
    for (const key of Object.keys(process.env)) if (!(key in saved)) delete process.env[key];
    Object.assign(process.env, saved);
    rmSync(scratch, { recursive: true, force: true });
  }
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  const [stage, piRuntimeDir, harnessPiDir, out] = process.argv.slice(2).map((path) => resolve(path));
  writeFileSync(out, `${JSON.stringify(await snapshot(stage, piRuntimeDir, harnessPiDir), null, 1)}\n`);
}
