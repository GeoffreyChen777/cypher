// What Pi receives from the subagents extension: every `registerTool`
// definition (as pi-registrations.mjs describes one), every command, and the
// prompt section it appends, for a parent chat and for a child chat
// (`PI_SUBAGENT_ROLE=child`), after the session has started (the parent's
// messaging tools are registered then). Loaded through the staged Pi's own
// extension loader.
//
// D5 (docs/design/runtimes.md §15.15) moved Pi's subagents from
// pi-agent-squad 0.9.0 and its four patches onto the shared Cypher tool
// (`tools/subagent.ts`, `extensions/cypher-subagents.ts`). The model-facing
// tools and the commands must not change in that move:
// subagent-registrations.staged.test.mjs compares this snapshot of the new
// extension with the one taken from the patched squad before it was deleted
// (fixtures/pi-subagents-bf6e9d35.json).
//
//   <stage>/bin/node subagent-registrations.mjs <stage> <extension entry> <out.json>
// writes the snapshot of one extension (the squad's `index.ts` on a stage that
// still has it, or `extensions/cypher-subagents.ts`).
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const hash = (text) => createHash("sha256").update(text).digest("hex").slice(0, 16);

/** One definition as data: functions by the hash of their source (`execute` by presence only). */
function describe(definition) {
  const out = {};
  for (const key of Object.keys(definition).sort()) {
    const value = definition[key];
    if (typeof value === "function") out[key] = key === "execute" ? "[function]" : `[function ${hash(value.toString())}]`;
    else out[key] = JSON.parse(JSON.stringify(value ?? null));
  }
  out["parameters#json"] = JSON.stringify(definition.parameters);
  return out;
}

/** A Pi `ExtensionContext` with what the extensions read at session start, in RPC mode. */
export function fakeContext(cwd, overrides = {}) {
  const statuses = [];
  return {
    cwd,
    mode: "rpc",
    hasUI: true,
    model: { provider: "anthropic", id: "claude-opus-5-5" },
    modelRegistry: { getAvailable: () => [] },
    sessionManager: { getEntries: () => [], getBranch: () => [], getSessionId: () => "snapshot" },
    ui: { setStatus: (key, text) => statuses.push([key, text]), notify: () => {}, select: async () => undefined },
    statuses,
    ...overrides,
  };
}

/** Load `entry` as Pi loads it, start a session, and describe what it registered and appends. */
export async function snapshotOne(stage, entry, env) {
  const loader = await import(pathToFileURL(join(stage, "pi", "dist", "core", "extensions", "loader.js")).href);
  const scratch = mkdtempSync(join(tmpdir(), "cypher-subagent-registrations-"));
  const saved = { ...process.env };
  try {
    for (const key of Object.keys(process.env)) if ((key.startsWith("CYPHER_") || key.startsWith("PI_SUBAGENT_")) && key !== "CYPHER_PI_RUNTIME_STAGE") delete process.env[key];
    const agentDir = join(scratch, "agent");
    mkdirSync(agentDir, { recursive: true });
    Object.assign(process.env, { PI_CODING_AGENT_DIR: agentDir, TMPDIR: scratch, ...env });
    const loaded = await loader.loadExtensions([entry], scratch);
    if (loaded.errors.length) throw new Error(loaded.errors.map((error) => error.error).join("; "));
    const [ext] = loaded.extensions;
    const ctx = fakeContext(scratch);
    for (const handler of ext.handlers.get("session_start") ?? []) await handler({ type: "session_start", reason: "startup" }, ctx);
    const options = { appendSystemPrompt: undefined };
    let systemPrompt;
    for (const handler of ext.handlers.get("before_agent_start") ?? []) {
      const result = await handler({ type: "before_agent_start", prompt: "hello", systemPrompt: "BASE", systemPromptOptions: options }, ctx);
      if (result?.systemPrompt) systemPrompt = result.systemPrompt;
    }
    const out = {
      tools: [...ext.tools.values()].map(({ definition }) => describe(definition)).sort((a, b) => a.name.localeCompare(b.name)),
      commands: [...ext.commands.entries()].map(([name, command]) => ({ name, description: command.description ?? null })).sort((a, b) => a.name.localeCompare(b.name)),
      appended: options.appendSystemPrompt ?? (systemPrompt ? systemPrompt.replace(/^BASE\n\n/, "") : null),
    };
    for (const handler of ext.handlers.get("session_shutdown") ?? []) await handler({ type: "session_shutdown" }, ctx);
    return out;
  } finally {
    for (const key of Object.keys(process.env)) if (!(key in saved)) delete process.env[key];
    Object.assign(process.env, saved);
    rmSync(scratch, { recursive: true, force: true });
  }
}

const CHILD_ENV = { PI_SUBAGENT_ROLE: "child", PI_SUBAGENT_RUN_ID: "run-1", PI_SUBAGENT_AGENT: "actor", PI_SUBAGENT_CHILD_INDEX: "0" };

/** The parent's and the child's registrations of one extension. */
export async function snapshot(stage, entry) {
  return { parent: await snapshotOne(stage, entry, {}), child: await snapshotOne(stage, entry, CHILD_ENV) };
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  const [stage, entry, out] = process.argv.slice(2).map((path) => resolve(path));
  writeFileSync(out, `${JSON.stringify(await snapshot(stage, entry), null, 1)}\n`);
}
