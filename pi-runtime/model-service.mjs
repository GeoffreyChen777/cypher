// Cypher's background model service (docs/design/runtimes.md §15.18): plain text completions for
// the engine's helper readings (progress readings, automatic titles), from one long-lived process
// instead of a whole agent per request.
//
//   node <runtime>/model-service.mjs        (no arguments; PI_CODING_AGENT_DIR, PI_PACKAGE_DIR)
//
// stdin, one JSON object per line:
//   {"id": "7", "model": "<provider>/<model>", "system": "...", "prompt": "...",
//    "reasoning": "minimal" | null, "maxTokens": 2048, "timeoutMs": 45000}
// (`reasoning` "minimal": the least thinking the model has, as a one-shot run's `--thinking
// minimal`; absent or null: the model's default. `maxTokens` and `system` are optional.)
// stdout, one line per request, in the order they finish (several may be in flight):
//   {"id": "7", "ok": true, "text": "..."}   |   {"id": "7", "ok": false, "error": "..."}
//
// - Pi's model runtime (auth.json, models.json, models-store.json and the bundled provider
//   packages' registrations, claude-driver/models.ts `piModelRegistry`) is built once, on the
//   first request, and kept. No agent loop, no extensions' tools or hooks, no session files.
// - `claude-bridge/<id>` (the Claude subscription) runs as the Agent SDK's one-off, tool-less
//   `query()` on the owner's Claude Code login, as the permission judge's completion does
//   (features/claude-one-off.ts). Never with the login's token against the API directly.
// - Secrets never travel through here: requests carry no credentials, errors are generic, and
//   console output of the loaded packages is silenced so nothing reaches stdout/stderr.
// - The process ends when stdin closes (the engine dropped it or died): no orphan outlives it.
import { existsSync, realpathSync } from "node:fs";
import { registerHooks } from "node:module";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const SUBSCRIPTION = "claude-bridge/";
/** Bounds on a request; the engine's own are tighter. */
export const LIMITS = Object.freeze({ maxLine: 4 * 1024 * 1024, maxTokens: 8192, timeoutMs: 300_000 });

class ServiceError extends Error {}

/** A request line, checked. Throws ServiceError with a message safe to answer. */
export function parseRequest(line) {
  if (line.length > LIMITS.maxLine) throw new ServiceError("request too large");
  let request;
  try { request = JSON.parse(line); } catch { throw new ServiceError("not JSON"); }
  if (!request || typeof request !== "object") throw new ServiceError("not an object");
  const { id, model, system = "", prompt } = request;
  if (typeof id !== "string" && typeof id !== "number") throw new ServiceError("missing id");
  if (typeof model !== "string" || !/^[^\s/]+\/\S+$/.test(model)) throw new ServiceError("model must be provider/model");
  if (typeof prompt !== "string" || !prompt) throw new ServiceError("missing prompt");
  if (typeof system !== "string") throw new ServiceError("system must be text");
  const maxTokens = Number.isInteger(request.maxTokens) && request.maxTokens > 0
    ? Math.min(request.maxTokens, LIMITS.maxTokens) : undefined;
  const timeoutMs = Number.isInteger(request.timeoutMs) && request.timeoutMs > 0
    ? Math.min(request.timeoutMs, LIMITS.timeoutMs) : LIMITS.timeoutMs;
  const minimal = request.reasoning === "minimal";
  return { id, model, system, prompt, maxTokens, timeoutMs, minimal };
}

function textOf(content) {
  return Array.isArray(content)
    ? content.filter((part) => part?.type === "text").map((part) => part.text).join("")
    : typeof content === "string" ? content : "";
}

/**
 * The service over its dependencies (tests pass fakes):
 * - `registry()`: a promise of Pi's `ModelRegistry` (built once; a failed build is retried on
 *   the next request);
 * - `sdkStream(model, request, options)`: the Agent SDK one-off as a Pi stream;
 * - `write(object)`: one answer line.
 */
export function createService({ registry, sdkStream, write }) {
  let built;
  const models = () => {
    built ??= Promise.resolve().then(registry).catch((error) => {
      built = undefined;
      throw error;
    });
    return built;
  };
  async function complete(request) {
    const signal = AbortSignal.timeout(request.timeoutMs);
    const context = {
      systemPrompt: request.system,
      messages: [{ role: "user", content: request.prompt, timestamp: Date.now() }],
    };
    let stream;
    if (request.model.startsWith(SUBSCRIPTION)) {
      if (!sdkStream) throw new ServiceError("the Claude subscription is not reachable here");
      stream = sdkStream(request.model.slice(SUBSCRIPTION.length), context, { signal });
    } else {
      let registryNow;
      try { registryNow = await models(); } catch { throw new ServiceError("Pi's model runtime is unavailable"); }
      const at = request.model.indexOf("/");
      const model = registryNow.find(request.model.slice(0, at), request.model.slice(at + 1));
      if (!model) throw new ServiceError("unknown model");
      stream = registryNow.streamSimple(model, context, {
        ...(request.minimal && model.reasoning ? { reasoning: "minimal" } : {}),
        ...(request.maxTokens ? { maxTokens: request.maxTokens } : {}),
        signal,
      });
    }
    const result = await stream.result();
    if (signal.aborted) throw new ServiceError("timed out");
    // The stream resolves with a failed message instead of throwing. Its text may quote the
    // provider's response, so only the fact goes back.
    if (result?.stopReason === "error" || result?.stopReason === "aborted") throw new ServiceError("the model returned an error");
    return textOf(result?.content);
  }
  return {
    /** Handle one stdin line; resolves once its answer is written. */
    async handle(line) {
      const trimmed = line.endsWith("\r") ? line.slice(0, -1) : line;
      if (!trimmed.trim()) return;
      let request;
      try {
        request = parseRequest(trimmed);
      } catch (error) {
        // An unparseable line has no id to answer: say so without echoing it.
        let id = null;
        try { id = JSON.parse(trimmed)?.id ?? null; } catch {}
        write({ id, ok: false, error: error instanceof ServiceError ? error.message : "bad request" });
        return;
      }
      try {
        write({ id: request.id, ok: true, text: await complete(request) });
      } catch (error) {
        write({ id: request.id, ok: false, error: error instanceof ServiceError ? error.message : "the request failed" });
      }
    },
  };
}

/**
 * Read LF-separated lines from `input`, each handled at once (requests run concurrently);
 * `onEnd(settled)` when it closes, `settled` resolving once the requests still running end.
 */
export function serve(service, input, onEnd) {
  let buffer = "";
  const pending = new Set();
  input.setEncoding("utf8");
  input.on("data", (chunk) => {
    buffer += chunk;
    if (buffer.length > LIMITS.maxLine * 2 && !buffer.includes("\n")) buffer = ""; // A runaway line: drop it rather than grow.
    let at;
    while ((at = buffer.indexOf("\n")) >= 0) {
      const line = buffer.slice(0, at);
      buffer = buffer.slice(at + 1);
      const job = service.handle(line).finally(() => pending.delete(job));
      pending.add(job);
    }
  });
  input.on("end", () => onEnd(Promise.allSettled([...pending])));
}

async function main() {
  const here = dirname(fileURLToPath(import.meta.url));
  const runtime = process.env.CYPHER_PI_RUNTIME_STAGE || here;
  const fromBundle = pathToFileURL(join(runtime, "npm", "package.json")).href;
  const piEntry = join(runtime, "pi", "dist", "index.js");
  // Bare imports of the loaded modules resolve from the bundle's npm tree (claude-driver/main.mjs).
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
  const out = process.stdout.write.bind(process.stdout);
  // Loaded packages must not write into the protocol or the engine's log.
  for (const name of ["log", "info", "warn", "error", "debug", "trace"]) console[name] = () => {};
  const agentDir = process.env.PI_CODING_AGENT_DIR;
  const { piModelRegistry } = await import(pathToFileURL(join(runtime, "claude-driver", "models.ts")).href);
  const oneOff = await import(pathToFileURL(join(runtime, "features", "claude-one-off.ts")).href);
  const query = oneOff.lazyQuery();
  const work = () => oneOff.oneOffDir();
  const service = createService({
    registry: async () => {
      if (!agentDir) throw new Error("no agent dir");
      const made = await piModelRegistry(runtime, agentDir, work());
      if (!made) throw new Error("no registry");
      return made;
    },
    sdkStream: (model, context, { signal }) => oneOff.sdkStream(query, model, context, { signal, env: oneOff.oneOffEnv(), cwd: work() }),
    write: (message) => out(`${JSON.stringify(message)}\n`),
  });
  // stdin closed: the engine let it go (idle, its own exit or a crash). Nobody reads the answers
  // still being written, so stop now rather than finish them.
  serve(service, process.stdin, () => process.exit(0));
  for (const signal of ["SIGTERM", "SIGINT", "SIGHUP"]) process.on(signal, () => process.exit(0));
}

// Through the Runtime's `current` link the entry runs under its real path.
if (process.argv[1] && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href) await main();
