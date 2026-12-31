// Cypher's shared multiplexed Pi worker (Layer 2b): hosts multiple isolated Pi Runtime
// sessions inside one Node/V8 process over a framed JSONL stdio protocol.
//
//   node <runtime>/pi-worker.mjs        (no arguments; PI_CODING_AGENT_DIR, PI_PACKAGE_DIR)
//
// Inbound JSONL frames (stdin):
//   {"type":"open","requestId":"...","sessionKey":"...","cwd":"...","sessionDir":"...",
//    "agentDir":"...","packageDir":"...","extensions":[...],"tools":[...]|null,"noMcp":bool,
//    "appendSystemPrompt":[...]|null,"appendSystemPromptText":"..."|null,
//    "model":"provider/id"|null,"thinking":"..."|null,"permissionLevelFile":"..."|null,
//    "env":{...}}
//   {"type":"rpc","sessionKey":"...","payload":{...}}   (Pi RPC command or extension_ui_response)
//   {"type":"level","sessionKey":"...","level":"workspace-write"}
//   {"type":"close","requestId":"...","sessionKey":"..."}
//   {"type":"stats","requestId":"..."}
//   {"type":"shutdown","requestId":"..."}
//
// Outbound JSONL frames (stdout):
//   {"type":"ready","protocol":1,"pid":123,"rssBytes":...}
//   {"type":"open_result","requestId":"...","sessionKey":"...","ok":true,"rssBytes":...}
//   {"type":"rpc","sessionKey":"...","payload":{...}}   (verbatim Pi RPC event/response/UI request)
//   {"type":"backgroundActivity","sessionKey":"...","active":true|false}
//   {"type":"closed","requestId":"..."|null,"sessionKey":"...","rssBytes":...,"openSessions":...,"completedSessions":...}
//   {"type":"stats","requestId":"...","pid":...,"rssBytes":...,"heapUsedBytes":...,"openSessions":...,"completedSessions":...,"sessions":[...]}
//   {"type":"error","requestId":"..."|null,"sessionKey":"..."|null,"error":"..."}
//
// Strict per-session isolation:
// - NEVER mutates `process.env` or calls `process.chdir()`.
// - Binds every session's lifecycle, extension loading, RPC handling, and event callbacks inside
//   an `AsyncLocalStorage<PiSessionContext>` (`session-context.ts`).
// - Tracks detached bash process groups per session (`session-pgroups.ts`), reporting
//   `backgroundActivity` transitions and reaping ONLY the closing session's process groups.
// - Shares compiled extension factories (keyed by canonical realpath + mtime/size) and one
//   `ModelRuntime` per `agentDir` (refreshed automatically when auth/models files change).
// - Ends cleanly when stdin closes or on SIGTERM/SIGINT/SIGHUP.
import * as crypto from "node:crypto";
import { existsSync, realpathSync, statSync } from "node:fs";
import { createRequire, registerHooks } from "node:module";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

export const PROTOCOL_VERSION = 1;
export const LIMITS = Object.freeze({
  maxLine: 16 * 1024 * 1024,
  disposeTimeoutMs: 5_000,
});

const SUBAGENT_TOOLS = new Set(["subagent", "send_message", "read_inbox", "reply_message"]);
const GOAL_TOOLS = new Set(["goal_complete", "goal_blocked", "goal_wait"]);
const MEMORY_TOOLS = new Set(["memory", "search_history", "read_history"]);
const DESKTOP_TOOLS = new Set(["desktop_windows", "desktop_inspect_ui", "desktop_screenshot", "desktop_act", "desktop_run"]);
const WEB_SEARCH_TOOLS = new Set(["web_search", "fetch_url", "search_web", "web_fetch"]);
const CODEMODE_TOOLS = new Set(["codemode", "tool_search"]);

/**
 * Decide whether a discovered extension path should load for a session.
 * Unconstrained runs (`lockedTools === undefined`) load every extension (100% parity),
 * except `desktop-tools.ts` / `cypher-desktop-tools.ts` which is excluded when
 * `desktopControlEnabled === false`.
 * Locked/minimal runs skip extensions whose tools cannot be offered by `lockedTools`,
 * while keeping `cypher-permissions.ts` whenever `lockedTools` is non-empty so `tool_call`
 * denials/floor enforcement stays intact.
 */
export function shouldLoadExtensionPath(extPath, filter) {
  if (!filter) return true;
  const name = basename(extPath);
  if (
    name === "desktop-tools.ts" ||
    name === "desktop-tools.js" ||
    name === "cypher-desktop-tools.ts" ||
    name === "cypher-desktop-tools.js"
  ) {
    if (filter.desktopControlEnabled === false) return false;
    if (filter.lockedTools === undefined) return true;
    const allowed = new Set(filter.lockedTools);
    return filter.desktopControlEnabled === true && [...DESKTOP_TOOLS].some((tool) => allowed.has(tool));
  }
  if (filter.lockedTools === undefined) return true;
  const allowed = new Set(filter.lockedTools);
  const normalized = extPath.replace(/\\/g, "/");

  if (name === "cypher-subagents.ts" || name === "cypher-subagents.js") {
    return [...SUBAGENT_TOOLS].some((tool) => allowed.has(tool));
  }
  if (name === "cypher-ask-user.ts" || name === "cypher-ask-user.js") {
    return allowed.has("ask_user");
  }
  if (name === "cypher-goal.ts" || name === "cypher-goal.js") {
    return [...GOAL_TOOLS].some((tool) => allowed.has(tool));
  }
  if (name === "cypher-codemode.ts" || name === "cypher-codemode.js") {
    return [...CODEMODE_TOOLS].some((tool) => allowed.has(tool));
  }
  if (name === "memory.ts" || name === "memory.js") {
    return filter.memoryEnabled === true && [...MEMORY_TOOLS].some((tool) => allowed.has(tool));
  }
  if (normalized.includes("/pi-codex-tools/")) {
    return allowed.has("apply_patch");
  }
  if (normalized.includes("/pi-web-search/")) {
    return [...WEB_SEARCH_TOOLS].some((tool) => allowed.has(tool));
  }
  if (name === "cypher-permissions.ts" || name === "cypher-permissions.js") {
    // Only skip when the session can invoke zero tools (e.g. tool-less summary pass).
    return allowed.size > 0;
  }
  if (name === "cypher-file-references.ts" || name === "cypher-file-references.js") {
    return allowed.size > 0;
  }
  return true;
}

/**
 * Compute built-in Pi extensions to disable for a session.
 * Matches `--no-mcp` and additionally disables `codemode` / `tool-search` when a locked
 * allowlist excludes them.
 */
export function disabledBuiltinsForSession(noMcp, lockedTools) {
  const disabled = new Set();
  if (noMcp) disabled.add("mcp");
  if (Array.isArray(lockedTools)) {
    const allowed = new Set(lockedTools);
    if (!allowed.has("codemode")) disabled.add("codemode");
    if (!allowed.has("tool_search")) disabled.add("tool-search");
  }
  return disabled.size > 0 ? [...disabled] : undefined;
}

function safeMemoryUsage(memoryUsage) {
  try {
    const usage = memoryUsage();
    return { rssBytes: usage.rss ?? 0, heapUsedBytes: usage.heapUsed ?? 0 };
  } catch {
    return { rssBytes: 0, heapUsedBytes: 0 };
  }
}

/**
 * Core multiplexed worker state machine (dependency-injected for fast unit tests).
 *
 * `openSession(openFrame, callbacks)` returns a session handle:
 *   `{ sendRpc(payload), setLevel(level), close() }`
 * where `callbacks` provides:
 *   `{ emitRpc(payload), emitBackgroundActivity(active), onUnexpectedClose() }`
 */
export function createWorker({
  openSession,
  write,
  memoryUsage = () => process.memoryUsage(),
  onShutdown,
}) {
  const sessions = new Map();
  const closing = new Map();
  let completedSessions = 0;
  let shuttingDown = false;

  const statsPayload = (requestId) => {
    const mem = safeMemoryUsage(memoryUsage);
    return {
      type: "stats",
      requestId: requestId ?? null,
      pid: process.pid,
      rssBytes: mem.rssBytes,
      heapUsedBytes: mem.heapUsedBytes,
      openSessions: sessions.size,
      completedSessions,
      sessions: [...sessions.keys()],
    };
  };

  async function closeOne(sessionKey, requestId = null) {
    const inFlight = closing.get(sessionKey);
    if (inFlight) {
      await inFlight;
      if (requestId !== null) {
        const mem = safeMemoryUsage(memoryUsage);
        write({
          type: "closed",
          requestId,
          sessionKey,
          rssBytes: mem.rssBytes,
          openSessions: sessions.size,
          completedSessions,
        });
      }
      return;
    }
    const entry = sessions.get(sessionKey);
    if (!entry) {
      if (requestId !== null) {
        const mem = safeMemoryUsage(memoryUsage);
        write({
          type: "closed",
          requestId,
          sessionKey,
          rssBytes: mem.rssBytes,
          openSessions: sessions.size,
          completedSessions,
        });
      }
      return;
    }
    const job = (async () => {
      try {
        await entry.close();
      } catch {
        // Session teardown errors never block slot release or worker health.
      }
      sessions.delete(sessionKey);
      completedSessions++;
    })().finally(() => {
      closing.delete(sessionKey);
    });
    closing.set(sessionKey, job);
    await job;
    const mem = safeMemoryUsage(memoryUsage);
    write({
      type: "closed",
      requestId,
      sessionKey,
      rssBytes: mem.rssBytes,
      openSessions: sessions.size,
      completedSessions,
    });
  }

  async function shutdownAll(requestId = null) {
    if (shuttingDown) return;
    shuttingDown = true;
    const keys = [...sessions.keys()];
    await Promise.allSettled(keys.map((key) => closeOne(key, null)));
    if (requestId !== null) {
      write({
        type: "shutdown_ok",
        requestId,
        completedSessions,
      });
    }
    await onShutdown?.();
  }

  async function handleFrame(frame) {
    if (!frame || typeof frame !== "object" || typeof frame.type !== "string") {
      write({ type: "error", requestId: null, sessionKey: null, error: "Invalid frame: missing type" });
      return;
    }
    const requestId = frame.requestId ?? null;
    switch (frame.type) {
      case "open": {
        const sessionKey = typeof frame.sessionKey === "string" ? frame.sessionKey : "";
        if (!sessionKey) {
          write({ type: "open_result", requestId, sessionKey: "", ok: false, error: "Missing sessionKey" });
          return;
        }
        if (shuttingDown) {
          write({ type: "open_result", requestId, sessionKey, ok: false, error: "Worker is shutting down" });
          return;
        }
        if (sessions.has(sessionKey) || closing.has(sessionKey)) {
          write({ type: "open_result", requestId, sessionKey, ok: false, error: `Session already open: ${sessionKey}` });
          return;
        }
        // Reserve the key synchronously while openSession awaits async init.
        let placeholder;
        const reserve = {
          pending: true,
          close: async () => {},
          sendRpc: () => {
            throw new Error(`Session is still opening: ${sessionKey}`);
          },
          setLevel: () => {},
        };
        placeholder = reserve;
        sessions.set(sessionKey, reserve);
        try {
          const handle = await openSession(frame, {
            emitRpc: (payload) => {
              if (sessions.get(sessionKey) === handle || sessions.get(sessionKey) === placeholder) {
                write({ type: "rpc", sessionKey, payload });
              }
            },
            emitBackgroundActivity: (active) => {
              if (sessions.get(sessionKey) === handle || sessions.get(sessionKey) === placeholder) {
                write({ type: "backgroundActivity", sessionKey, active: Boolean(active) });
              }
            },
            requestClose: () => {
              void closeOne(sessionKey, null);
            },
          });
          if (shuttingDown || sessions.get(sessionKey) !== placeholder) {
            await handle.close().catch(() => {});
            write({ type: "open_result", requestId, sessionKey, ok: false, error: "Session closed during open" });
            return;
          }
          sessions.set(sessionKey, handle);
          const mem = safeMemoryUsage(memoryUsage);
          write({ type: "open_result", requestId, sessionKey, ok: true, rssBytes: mem.rssBytes });
        } catch (error) {
          if (sessions.get(sessionKey) === placeholder) sessions.delete(sessionKey);
          write({
            type: "open_result",
            requestId,
            sessionKey,
            ok: false,
            error: error instanceof Error ? error.message : String(error),
          });
        }
        return;
      }
      case "rpc": {
        const sessionKey = typeof frame.sessionKey === "string" ? frame.sessionKey : "";
        const entry = sessions.get(sessionKey);
        if (!entry || entry.pending || closing.has(sessionKey)) {
          const cmd = frame.payload && typeof frame.payload === "object" ? frame.payload : undefined;
          if (cmd && cmd.type !== "extension_ui_response") {
            write({
              type: "rpc",
              sessionKey,
              payload: {
                id: cmd.id,
                type: "response",
                command: cmd.type ?? "unknown",
                success: false,
                error: `Session not open: ${sessionKey}`,
              },
            });
          } else {
            write({ type: "error", requestId, sessionKey, error: `Session not open: ${sessionKey}` });
          }
          return;
        }
        try {
          await entry.sendRpc(frame.payload);
        } catch (error) {
          const cmd = frame.payload && typeof frame.payload === "object" ? frame.payload : undefined;
          write({
            type: "rpc",
            sessionKey,
            payload: {
              id: cmd?.id,
              type: "response",
              command: cmd?.type ?? "unknown",
              success: false,
              error: error instanceof Error ? error.message : String(error),
            },
          });
        }
        return;
      }
      case "level": {
        const sessionKey = typeof frame.sessionKey === "string" ? frame.sessionKey : "";
        const entry = sessions.get(sessionKey);
        if (entry && !entry.pending && typeof frame.level === "string") {
          try {
            entry.setLevel(frame.level);
          } catch {
            // Best-effort live level push; the level file remains authoritative.
          }
        }
        return;
      }
      case "close": {
        const sessionKey = typeof frame.sessionKey === "string" ? frame.sessionKey : "";
        await closeOne(sessionKey, requestId);
        return;
      }
      case "stats": {
        write(statsPayload(requestId));
        return;
      }
      case "shutdown": {
        await shutdownAll(requestId);
        return;
      }
      default: {
        write({
          type: "error",
          requestId,
          sessionKey: typeof frame.sessionKey === "string" ? frame.sessionKey : null,
          error: `Unknown frame type: ${frame.type}`,
        });
      }
    }
  }

  return {
    async handleLine(line) {
      const trimmed = line.endsWith("\r") ? line.slice(0, -1) : line;
      if (!trimmed.trim()) return;
      if (trimmed.length > LIMITS.maxLine) {
        write({ type: "error", requestId: null, sessionKey: null, error: "Frame exceeds max line length" });
        return;
      }
      let frame;
      try {
        frame = JSON.parse(trimmed);
      } catch (error) {
        write({
          type: "error",
          requestId: null,
          sessionKey: null,
          error: `Failed to parse frame: ${error instanceof Error ? error.message : String(error)}`,
        });
        return;
      }
      await handleFrame(frame);
    },
    shutdown: () => shutdownAll(null),
    get openSessionCount() {
      return sessions.size;
    },
    get completedSessionCount() {
      return completedSessions;
    },
  };
}

/**
 * Attach an LF-framed JSONL reader to `input`. Dispatches frames immediately so multiple
 * sessions run concurrently; calls `onEnd(settled)` on EOF.
 */
export function serveWorker(worker, input, onEnd) {
  let buffer = "";
  const pending = new Set();
  input.setEncoding("utf8");
  const onData = (chunk) => {
    buffer += chunk;
    if (buffer.length > LIMITS.maxLine * 2 && !buffer.includes("\n")) {
      buffer = "";
      return;
    }
    let at;
    while ((at = buffer.indexOf("\n")) >= 0) {
      const line = buffer.slice(0, at);
      buffer = buffer.slice(at + 1);
      const job = worker.handleLine(line).finally(() => pending.delete(job));
      pending.add(job);
    }
  };
  const onInputEnd = () => {
    if (buffer.trim()) {
      const tail = buffer;
      buffer = "";
      const job = worker.handleLine(tail).finally(() => pending.delete(job));
      pending.add(job);
    }
    onEnd?.(Promise.allSettled([...pending]));
  };
  input.on("data", onData);
  input.once("end", onInputEnd);
  return () => {
    input.off("data", onData);
    input.off("end", onInputEnd);
  };
}

/** Stat signature of files that determine an `agentDir`'s ModelRuntime catalog & auth. */
function modelRuntimeStamp(agentDir) {
  const files = [
    join(agentDir, "auth.json"),
    join(agentDir, "models.json"),
    join(agentDir, "models-store.json"),
    join(agentDir, "extension-settings", "provider-newapi.json"),
  ];
  return files
    .map((file) => {
      try {
        const st = statSync(file);
        return `${st.mtimeMs}:${st.size}`;
      } catch {
        return "-";
      }
    })
    .join("|");
}

function fileStamp(filePath) {
  try {
    const st = statSync(filePath);
    return `${st.mtimeMs}:${st.size}`;
  } catch {
    return "";
  }
}

/** Build the exact jiti module alias map Pi's own `core/extensions/loader.js` uses. */
function buildPiJitiAliases(piDir) {
  const loaderJs = join(piDir, "dist", "core", "extensions", "loader.js");
  const req = createRequire(loaderJs);
  const packageIndex = join(piDir, "dist", "index.js");
  const piAiCompatEntry = join(piDir, "dist", "core", "extensions", "pi-ai-extension-view.js");
  const resolveEsm = (specifier) => fileURLToPath(import.meta.resolve(specifier));
  const typeboxEntry = req.resolve("typebox");
  const typeboxCompileEntry = req.resolve("typebox/compile");
  const typeboxValueEntry = req.resolve("typebox/value");
  const piAgentCoreEntry = resolveEsm("@earendil-works/pi-agent-core");
  const piTuiEntry = resolveEsm("@earendil-works/pi-tui");
  const piAiModelsEntry = resolveEsm("@earendil-works/pi-ai/models");
  const piAiOauthEntry = resolveEsm("@earendil-works/pi-ai/oauth");
  const piAiProvidersEntry = resolveEsm("@earendil-works/pi-ai/providers/all");
  return {
    "@earendil-works/pi-coding-agent": packageIndex,
    "@earendil-works/pi-agent-core": piAgentCoreEntry,
    "@earendil-works/pi-tui": piTuiEntry,
    "@earendil-works/pi-ai/providers/all": piAiProvidersEntry,
    "@earendil-works/pi-ai/compat": piAiCompatEntry,
    "@earendil-works/pi-ai/models": piAiModelsEntry,
    "@earendil-works/pi-ai/oauth": piAiOauthEntry,
    "@earendil-works/pi-ai": piAiCompatEntry,
    "@mariozechner/pi-coding-agent": packageIndex,
    "@mariozechner/pi-agent-core": piAgentCoreEntry,
    "@mariozechner/pi-tui": piTuiEntry,
    "@mariozechner/pi-ai/providers/all": piAiProvidersEntry,
    "@mariozechner/pi-ai/compat": piAiCompatEntry,
    "@mariozechner/pi-ai/models": piAiModelsEntry,
    "@mariozechner/pi-ai/oauth": piAiOauthEntry,
    "@mariozechner/pi-ai": piAiCompatEntry,
    typebox: typeboxEntry,
    "typebox/compile": typeboxCompileEntry,
    "typebox/value": typeboxValueEntry,
    "@sinclair/typebox": typeboxEntry,
    "@sinclair/typebox/compile": typeboxCompileEntry,
    "@sinclair/typebox/value": typeboxValueEntry,
  };
}

/**
 * Build the real Pi session opener backed by Pi's internal SDK, a shared worker-level
 * compiled extension factory cache, and a shared per-`agentDir` `ModelRuntime`.
 */
export async function createRealSessionOpener(runtimeDir) {
  const piDir = realpathSync(join(runtimeDir, "pi"));
  const piUrl = (rel) => pathToFileURL(join(piDir, "dist", rel)).href;

  const [
    sessionContextMod,
    sessionPgroupsMod,
    sdkMod,
    runtimeMod,
    resourceLoaderMod,
    extLoaderMod,
    modelRuntimeMod,
    modelResolverMod,
    settingsMod,
    sessionManagerMod,
    sourceInfoMod,
    pathsMod,
    eventBusMod,
    httpDispatcherMod,
    trustMod,
    builtinExtMod,
    jsonEventMod,
    themeMod,
    jitiLoaderMod,
    shellUtilsMod,
  ] = await Promise.all([
    import(pathToFileURL(join(runtimeDir, "session-context.ts")).href),
    import(pathToFileURL(join(runtimeDir, "session-pgroups.ts")).href),
    import(piUrl("core/sdk.js")),
    import(piUrl("core/agent-session-runtime.js")),
    import(piUrl("core/resource-loader.js")),
    import(piUrl("core/extensions/loader.js")),
    import(piUrl("core/model-runtime.js")),
    import(piUrl("core/model-resolver.js")),
    import(piUrl("core/settings-manager.js")),
    import(piUrl("core/session-manager.js")),
    import(piUrl("core/source-info.js")),
    import(piUrl("utils/paths.js")),
    import(piUrl("core/event-bus.js")),
    import(piUrl("core/http-dispatcher.js")),
    import(piUrl("core/trust-manager.js")),
    import(piUrl("extensions/index.js")),
    import(piUrl("modes/json-event.js")),
    import(piUrl("modes/interactive/theme/theme.js")),
    import(piUrl("core/extensions/jiti-loader.js")),
    import(piUrl("utils/shell.js")),
  ]);

  const { createSessionContext, runWithSessionContext } = sessionContextMod;
  const { SessionProcessGroups } = sessionPgroupsMod;
  const { createAgentSessionFromServices } = sdkMod;
  const { createAgentSessionRuntime } = runtimeMod;
  const { DefaultResourceLoader } = resourceLoaderMod;
  const { createExtensionRuntime, loadExtensionFromFactory } = extLoaderMod;
  const { ModelRuntime } = modelRuntimeMod;
  const { resolveCliModel, resolveModelScopeWithDiagnostics } = modelResolverMod;
  const { SettingsManager } = settingsMod;
  const { SessionManager } = sessionManagerMod;
  const { BUILTIN_PATH_PREFIX } = sourceInfoMod;
  const { canonicalizePath, resolvePath } = pathsMod;
  const { createEventBus } = eventBusMod;
  const { applyHttpProxySettings, configureHttpDispatcher } = httpDispatcherMod;
  const { hasTrustRequiringProjectResources, ProjectTrustStore } = trustMod;
  const { builtInExtensions } = builtinExtMod;
  const { toJsonEvent } = jsonEventMod;
  const { theme } = themeMod;
  const { createJiti } = jitiLoaderMod;
  const { killTrackedDetachedChildren } = shellUtilsMod;

  const aliases = buildPiJitiAliases(piDir);
  // Shared jiti instance + factory cache so every TS extension & its imported modules
  // (policy/core.ts, features/translation.ts, tools/*.ts) compile ONCE per worker,
  // regardless of how many distinct cwds sessions run in.
  let sharedJiti = createJiti(piUrl("core/extensions/loader.js"), {
    moduleCache: true,
    alias: aliases,
  });
  const factoryCache = new Map();

  async function loadCompiledFactory(resolvedPath) {
    const canonical = canonicalizePath(resolvedPath);
    const stamp = fileStamp(canonical);
    const cached = factoryCache.get(canonical);
    if (cached && cached.stamp === stamp) return cached.factory;
    if (cached && cached.stamp !== stamp) {
      // File changed on disk: rebuild jiti so updated TS sources recompile cleanly.
      factoryCache.clear();
      sharedJiti = createJiti(piUrl("core/extensions/loader.js"), {
        moduleCache: true,
        alias: aliases,
      });
    }
    const factory = await sharedJiti.import(canonical, { default: true });
    if (typeof factory !== "function") return undefined;
    factoryCache.set(canonical, { stamp, factory });
    return factory;
  }

  /**
   * Subclass of Pi's `DefaultResourceLoader` that:
   * 1. Uses the worker's `factoryCache` instead of Pi's cwd-clearing `extensionCache`
   *    (preventing duplicate jiti recompilation across different project cwds).
   * 2. Filters out unneeded extensions for locked/minimal runs (`shouldLoadExtensionPath`).
   * 3. Preserves exact `extension.path` / `resolvedPath` / `sourceInfo` for parity.
   */
  class WorkerResourceLoader extends DefaultResourceLoader {
    constructor(options, extensionFilter) {
      super(options);
      this.workerExtensionFilter = extensionFilter;
    }

    async loadDiskExtensionPaths(diskPaths, runtime) {
      const extensions = [];
      const errors = [];
      const warnings = [];
      const resolvedEventBus = this.eventBus ?? createEventBus();
      const resolvedRuntime = runtime ?? createExtensionRuntime();
      for (const extPath of diskPaths) {
        if (!shouldLoadExtensionPath(extPath, this.workerExtensionFilter)) continue;
        const resolvedPath = resolvePath(extPath, this.cwd, { normalizeUnicodeSpaces: true });
        try {
          const factory = await loadCompiledFactory(resolvedPath);
          if (!factory) {
            errors.push({ path: extPath, error: `Extension does not export a valid factory function: ${extPath}` });
            continue;
          }
          const extension = await loadExtensionFromFactory(factory, this.cwd, resolvedEventBus, resolvedRuntime, resolvedPath);
          extensions.push(extension);
        } catch (err) {
          errors.push({ path: extPath, error: `Failed to load extension: ${err instanceof Error ? err.message : String(err)}` });
        }
      }
      return { extensions, errors, warnings, runtime: resolvedRuntime };
    }

    async loadExtensionPaths(paths, runtime) {
      const isBuiltinPath = (p) => p.startsWith(BUILTIN_PATH_PREFIX);
      const diskPaths = paths.filter((p) => !isBuiltinPath(p));
      const result = await this.loadDiskExtensionPaths(diskPaths, runtime);
      for (const p of paths.filter(isBuiltinPath)) {
        const builtin = this.builtinExtensions.get(p.slice(BUILTIN_PATH_PREFIX.length));
        if (!builtin) {
          result.errors.push({ path: p, error: `Unknown built-in extension: ${p}` });
          continue;
        }
        try {
          const extension = await loadExtensionFromFactory(builtin.factory, this.cwd, this.eventBus, result.runtime, p);
          extension.hidden = true;
          extension.replaceable = builtin.replaceable === true;
          result.extensions.push(extension);
        } catch (error) {
          result.errors.push({ path: p, error: error instanceof Error ? error.message : "failed to load extension" });
        }
      }
      return result;
    }

    async loadCurrentExtensionSet(options) {
      const resolvedPaths = await this.packageManager.resolve();
      const cliExtensionPaths = await this.packageManager.resolveExtensionSources(this.additionalExtensionPaths, {
        temporary: true,
      });
      const enabledExtensions = resolvedPaths.extensions.filter((r) => r.enabled).map((r) => r.path);
      const cliEnabledExtensions = cliExtensionPaths.extensions.filter((r) => r.enabled).map((r) => r.path);
      const extensionPaths = (this.noExtensions ? cliEnabledExtensions : this.mergePaths(cliEnabledExtensions, enabledExtensions))
        .filter((p) => !p.startsWith(BUILTIN_PATH_PREFIX));
      const extensionsResult = await this.loadDiskExtensionPaths(extensionPaths, undefined);
      if (options.includeInlineFactories) {
        const inlineExtensions = await this.loadExtensionFactories(extensionsResult.runtime);
        extensionsResult.extensions.push(...inlineExtensions.extensions);
        extensionsResult.errors.push(...inlineExtensions.errors);
      }
      return extensionsResult;
    }
  }

  // Shared ModelRuntime per agentDir (serialized initialization/refresh, concurrent reads/streams).
  const modelRuntimes = new Map();
  let runtimeInitTail = Promise.resolve();
  const withRuntimeInitLock = (fn) => {
    const next = runtimeInitTail.then(fn, fn);
    runtimeInitTail = next.then(
      () => undefined,
      () => undefined,
    );
    return next;
  };
  let httpConfigured = false;

  async function acquireModelRuntime(agentDir, extensionsResult) {
    const diagnostics = [];
    const hasVirtualModels = extensionsResult.runtime.pendingVirtualModelRegistrations.length > 0;
    if (hasVirtualModels) {
      // Session-local ModelRuntime whenever an extension defines custom virtual models.
      const local = await ModelRuntime.create({
        authPath: join(agentDir, "auth.json"),
        modelsPath: join(agentDir, "models.json"),
        signal: AbortSignal.timeout(15_000),
      });
      applyPendingProviders(local, extensionsResult, diagnostics, null);
      await local.refresh({ allowNetwork: false });
      return { modelRuntime: local, diagnostics };
    }

    const key = resolve(agentDir);
    const stamp = modelRuntimeStamp(key);
    let entry = modelRuntimes.get(key);
    let needsRefresh = false;
    if (!entry) {
      const runtime = await ModelRuntime.create({
        authPath: join(key, "auth.json"),
        modelsPath: join(key, "models.json"),
        signal: AbortSignal.timeout(15_000),
        refreshOnCreate: false,
      });
      entry = {
        runtime,
        stamp,
        registeredProviders: new Set(),
        registeredNativeProviders: new Set(),
        networkRefreshed: false,
      };
      modelRuntimes.set(key, entry);
      needsRefresh = true;
    } else if (entry.stamp !== stamp) {
      entry.stamp = stamp;
      entry.registeredProviders.clear();
      entry.registeredNativeProviders.clear();
      needsRefresh = true;
    }

    const added = applyPendingProviders(entry.runtime, extensionsResult, diagnostics, entry);
    if (needsRefresh || added) {
      await entry.runtime.refresh({ allowNetwork: false });
    }
    const modelsJsonError = entry.runtime.getError();
    if (modelsJsonError) {
      diagnostics.push({ type: "warning", message: `models.json error: ${modelsJsonError}` });
    }
    // Kick off one background network catalog refresh per worker/agentDir (matches main.js:854).
    const offline = process.env.PI_OFFLINE === "1" || process.env.PI_OFFLINE === "true";
    if (!offline && !entry.networkRefreshed) {
      entry.networkRefreshed = true;
      const controller = new AbortController();
      const timeout = setTimeout(() => controller.abort(), 15_000);
      timeout.unref?.();
      void entry.runtime
        .refresh({ signal: controller.signal })
        .catch(() => {})
        .finally(() => clearTimeout(timeout));
    }
    return { modelRuntime: entry.runtime, diagnostics };
  }

  function applyPendingProviders(modelRuntime, extensionsResult, diagnostics, cacheEntry) {
    let added = false;
    for (const { name, config, extensionPath } of extensionsResult.runtime.pendingProviderRegistrations) {
      if (cacheEntry && cacheEntry.registeredProviders.has(name)) continue;
      try {
        modelRuntime.registerProvider(name, config);
        cacheEntry?.registeredProviders.add(name);
        added = true;
      } catch (error) {
        diagnostics.push({
          type: "error",
          message: `Extension "${extensionPath}" error: ${error instanceof Error ? error.message : String(error)}`,
        });
      }
    }
    extensionsResult.runtime.pendingProviderRegistrations = [];

    for (const { provider, extensionPath } of extensionsResult.runtime.pendingNativeProviderRegistrations) {
      const id = provider?.id;
      if (cacheEntry && id && cacheEntry.registeredNativeProviders.has(id)) continue;
      try {
        modelRuntime.registerNativeProvider(provider);
        if (id) cacheEntry?.registeredNativeProviders.add(id);
        added = true;
      } catch (error) {
        diagnostics.push({
          type: "error",
          message: `Extension "${extensionPath}" error: ${error instanceof Error ? error.message : String(error)}`,
        });
      }
    }
    extensionsResult.runtime.pendingNativeProviderRegistrations = [];

    for (const { definition, extensionPath } of extensionsResult.runtime.pendingVirtualModelRegistrations) {
      try {
        modelRuntime.registerVirtualModel(definition);
        added = true;
      } catch (error) {
        diagnostics.push({
          type: "error",
          message: `Extension "${extensionPath}" error: ${error instanceof Error ? error.message : String(error)}`,
        });
      }
    }
    extensionsResult.runtime.pendingVirtualModelRegistrations = [];
    return added;
  }

  async function openSession(frame, callbacks) {
    const cwd = resolvePath(frame.cwd || process.cwd());
    const agentDir = resolvePath(frame.agentDir || process.env.PI_CODING_AGENT_DIR || join(runtimeDir, "..", "agent"));
    const packageDir = frame.packageDir || process.env.PI_PACKAGE_DIR || join(runtimeDir, "pi");
    const sessionDir = frame.sessionDir ? resolvePath(frame.sessionDir) : undefined;
    const lockedTools = Array.isArray(frame.tools) ? frame.tools.map(String) : undefined;
    const noMcp = Boolean(frame.noMcp);
    const additionalExtensionPaths = Array.isArray(frame.extensions) ? frame.extensions.map(String) : [];
    const desktopToolsModule =
      typeof frame.desktopToolsModule === "string" && frame.desktopToolsModule.length > 0
        ? frame.desktopToolsModule
        : undefined;
    if (desktopToolsModule && !additionalExtensionPaths.includes(desktopToolsModule)) {
      additionalExtensionPaths.push(desktopToolsModule);
    }

    const pgroups = new SessionProcessGroups({
      onBackgroundActivity: (active) => sessionCtx.setBackgroundActivity("bash", active),
    });

    const rawEnv = frame.env && typeof frame.env === "object" ? { ...frame.env } : undefined;
    const envWithDesktop =
      desktopToolsModule && lockedTools === undefined
        ? { ...(rawEnv ?? {}), ...(rawEnv?.CYPHER_DESKTOP_CONTROL === undefined ? { CYPHER_DESKTOP_CONTROL: "1" } : {}) }
        : rawEnv;

    const sessionCtx = createSessionContext({
      sessionKey: frame.sessionKey,
      cwd,
      agentDir,
      packageDir,
      env: envWithDesktop,
      desktopGrant: typeof frame.desktopGrant === "string" ? frame.desktopGrant : undefined,
      hasToolAllowlist: lockedTools !== undefined,
      lockedTools,
      mcpEnabled: !noMcp,
      permissionLevelFile: typeof frame.permissionLevelFile === "string" ? frame.permissionLevelFile : undefined,
      pgroups,
      onBackgroundActivity: (active) => callbacks.emitBackgroundActivity(active),
    });

    const extensionFilter = {
      lockedTools,
      memoryEnabled: sessionCtx.memoryEnabled,
      desktopControlEnabled: sessionCtx.desktopControlEnabled,
    };
    const disabledBuiltinExtensions = disabledBuiltinsForSession(noMcp, lockedTools);
    const appendSystemPromptPaths = Array.isArray(frame.appendSystemPrompt) ? frame.appendSystemPrompt.map(String) : undefined;
    const appendSystemPromptText = typeof frame.appendSystemPromptText === "string" && frame.appendSystemPromptText.length > 0
      ? frame.appendSystemPromptText
      : undefined;

    const trustStore = new ProjectTrustStore(agentDir);
    const createRuntime = async ({ cwd: rtCwd, agentDir: rtAgentDir, sessionManager, sessionStartEvent }) =>
      runWithSessionContext(sessionCtx, () =>
        withRuntimeInitLock(async () => {
          const hasTrust = hasTrustRequiringProjectResources(rtCwd);
          const projectTrusted = trustStore.get(rtCwd) ?? !hasTrust;
          const settingsManager = SettingsManager.create(rtCwd, rtAgentDir, { projectTrusted });
          if (!httpConfigured) {
            httpConfigured = true;
            applyHttpProxySettings(settingsManager.getGlobalSettings().httpProxy);
            configureHttpDispatcher(settingsManager.getHttpIdleTimeoutMs());
          }
          const resourceLoader = new WorkerResourceLoader(
            {
              cwd: rtCwd,
              agentDir: rtAgentDir,
              settingsManager,
              additionalExtensionPaths,
              disabledBuiltinExtensions,
              extensionFactories: [...builtInExtensions],
              ...(appendSystemPromptPaths ? { appendSystemPrompt: appendSystemPromptPaths } : {}),
              ...(appendSystemPromptText
                ? { appendSystemPrompt: [], appendSystemPromptOverride: () => [appendSystemPromptText] }
                : {}),
            },
            extensionFilter,
          );
          await resourceLoader.reload();
          const extensionsResult = resourceLoader.getExtensions();
          const { modelRuntime, diagnostics: modelDiagnostics } = await acquireModelRuntime(rtAgentDir, extensionsResult);
          const services = {
            cwd: rtCwd,
            agentDir: rtAgentDir,
            modelRuntime,
            settingsManager,
            resourceLoader,
            diagnostics: modelDiagnostics,
          };

          const diagnostics = [
            ...modelDiagnostics,
            ...extensionsResult.errors.map(({ path: p, error }) => ({
              type: "error",
              message: `Failed to load extension "${p}": ${error}`,
            })),
          ];

          const modelPatterns = settingsManager.getEnabledModels();
          const { scopedModels } =
            modelPatterns && modelPatterns.length > 0
              ? await resolveModelScopeWithDiagnostics(modelPatterns, modelRuntime, {
                  signal: AbortSignal.timeout(15_000),
                })
              : { scopedModels: [] };

          let model;
          let thinkingLevel = typeof frame.thinking === "string" && frame.thinking ? frame.thinking : undefined;
          let cliThinkingFromModel = false;
          if (typeof frame.model === "string" && frame.model) {
            const resolved = resolveCliModel({
              cliModel: frame.model,
              cliThinking: thinkingLevel,
              inlineApiKey: false,
              modelRuntime,
            });
            if (resolved.model) {
              model = resolved.model;
              if (!thinkingLevel && resolved.thinkingLevel) {
                thinkingLevel = resolved.thinkingLevel;
                cliThinkingFromModel = true;
              }
            }
          }

          const created = await createAgentSessionFromServices({
            services,
            sessionManager,
            sessionStartEvent,
            model,
            thinkingLevel,
            scopedModels: scopedModels.length > 0 ? scopedModels.map((sm) => ({ model: sm.model, thinkingLevel: sm.thinkingLevel })) : undefined,
            tools: lockedTools,
          });
          if (created.session.model && (thinkingLevel !== undefined || cliThinkingFromModel)) {
            created.session.setThinkingLevel(created.session.thinkingLevel);
          }
          return { ...created, services, diagnostics };
        }),
      );

    const sessionManager = sessionDir ? SessionManager.create(cwd, sessionDir) : SessionManager.inMemory(cwd);
    const runtimeHost = await runWithSessionContext(sessionCtx, () =>
      createAgentSessionRuntime(createRuntime, { cwd, agentDir, sessionManager }),
    );

    const hasRuntimeErrors = runtimeHost.diagnostics.some((d) => d.type === "error");
    if (hasRuntimeErrors) {
      const msg = runtimeHost.diagnostics
        .filter((d) => d.type === "error")
        .map((d) => d.message)
        .join("; ");
      await runWithSessionContext(sessionCtx, () => runtimeHost.dispose()).catch(() => {});
      await sessionCtx.runCloseHooks();
      pgroups.reapAll();
      throw new Error(msg || "Pi runtime initialization failed");
    }

    // Per-session RPC adapter (mirrors Pi's `modes/rpc/rpc-mode.js` command & UI contract verbatim).
    let session = runtimeHost.session;
    let unsubscribe;
    const pendingExtensionRequests = new Map();
    let shutdownRequested = false;
    let closed = false;
    let activeCommands = 0;

    const emit = (payload) => {
      if (!closed) callbacks.emitRpc(payload);
    };
    const okResp = (id, command, data) =>
      data === undefined
        ? { id, type: "response", command, success: true }
        : { id, type: "response", command, success: true, data };
    const errResp = (id, command, message) => ({ id, type: "response", command, success: false, error: message });

    function checkShutdownRequested() {
      if (!shutdownRequested || closed || activeCommands > 0 || !session.isIdle) return;
      callbacks.requestClose();
    }

    function createDialogPromise(opts, defaultValue, request, parseResponse) {
      if (closed || opts?.signal?.aborted) return Promise.resolve(defaultValue);
      const id = crypto.randomUUID();
      return new Promise((resolvePromise, rejectPromise) => {
        let timeoutId;
        const cleanup = () => {
          if (timeoutId) clearTimeout(timeoutId);
          opts?.signal?.removeEventListener("abort", onAbort);
          pendingExtensionRequests.delete(id);
        };
        const onAbort = () => {
          cleanup();
          resolvePromise(defaultValue);
        };
        opts?.signal?.addEventListener("abort", onAbort, { once: true });
        if (opts?.timeout) {
          timeoutId = setTimeout(() => {
            cleanup();
            resolvePromise(defaultValue);
          }, opts.timeout);
          timeoutId.unref?.();
        }
        pendingExtensionRequests.set(id, {
          resolve: (response) => {
            cleanup();
            resolvePromise(parseResponse(response));
          },
          reject: rejectPromise,
        });
        emit({ type: "extension_ui_request", id, ...request });
      });
    }

    const createExtensionUIContext = () => ({
      select: (title, options, opts) =>
        createDialogPromise(opts, undefined, { method: "select", title, options, timeout: opts?.timeout }, (r) =>
          "cancelled" in r && r.cancelled ? undefined : "value" in r ? r.value : undefined,
        ),
      confirm: (title, message, opts) =>
        createDialogPromise(opts, false, { method: "confirm", title, message, timeout: opts?.timeout }, (r) =>
          "cancelled" in r && r.cancelled ? false : "confirmed" in r ? r.confirmed : false,
        ),
      input: (title, placeholder, opts) =>
        createDialogPromise(opts, undefined, { method: "input", title, placeholder, timeout: opts?.timeout }, (r) =>
          "cancelled" in r && r.cancelled ? undefined : "value" in r ? r.value : undefined,
        ),
      notify(message, type) {
        emit({ type: "extension_ui_request", id: crypto.randomUUID(), method: "notify", message, notifyType: type });
      },
      onTerminalInput() {
        return () => {};
      },
      setStatus(key, text) {
        emit({ type: "extension_ui_request", id: crypto.randomUUID(), method: "setStatus", statusKey: key, statusText: text });
      },
      setWorkingMessage() {},
      setWorkingVisible() {},
      setWorkingIndicator() {},
      setHiddenThinkingLabel() {},
      setWidget(key, content, options) {
        if (content === undefined || Array.isArray(content)) {
          emit({
            type: "extension_ui_request",
            id: crypto.randomUUID(),
            method: "setWidget",
            widgetKey: key,
            widgetLines: content,
            widgetPlacement: options?.placement,
          });
        }
      },
      setFooter() {},
      setHeader() {},
      setTitle(title) {
        emit({ type: "extension_ui_request", id: crypto.randomUUID(), method: "setTitle", title });
      },
      async custom() {
        return undefined;
      },
      pasteToEditor(text) {
        this.setEditorText(text);
      },
      setEditorText(text) {
        emit({ type: "extension_ui_request", id: crypto.randomUUID(), method: "set_editor_text", text });
      },
      getEditorText() {
        return "";
      },
      async editor(title, prefill) {
        if (closed) return undefined;
        const id = crypto.randomUUID();
        return new Promise((resolvePromise, rejectPromise) => {
          pendingExtensionRequests.set(id, {
            resolve: (response) => {
              if ("cancelled" in response && response.cancelled) resolvePromise(undefined);
              else if ("value" in response) resolvePromise(response.value);
              else resolvePromise(undefined);
            },
            reject: rejectPromise,
          });
          emit({ type: "extension_ui_request", id, method: "editor", title, prefill });
        });
      },
      addAutocompleteProvider() {},
      setEditorComponent() {},
      getEditorComponent() {
        return undefined;
      },
      get theme() {
        return theme;
      },
      getAllThemes() {
        return [];
      },
      getTheme() {
        return undefined;
      },
      setTheme() {
        return { success: false, error: "Theme switching not supported in RPC mode" };
      },
      getToolsExpanded() {
        return false;
      },
      setToolsExpanded() {},
    });

    const rebindSession = async () => {
      session = runtimeHost.session;
      unsubscribe?.();
      unsubscribe = session.subscribe((event) => {
        runWithSessionContext(sessionCtx, () => {
          emit(toJsonEvent(event));
          if (event.type === "agent_settled") checkShutdownRequested();
        });
      });
      await runWithSessionContext(sessionCtx, () =>
        session.bindExtensions({
          uiContext: createExtensionUIContext(),
          mode: "rpc",
          commandContextActions: {
            waitForIdle: () => session.waitForIdle(),
            newSession: async (options) => runtimeHost.newSession(options),
            fork: async (entryId, forkOptions) => {
              const result = await runtimeHost.fork(entryId, forkOptions);
              return { cancelled: result.cancelled };
            },
            navigateTree: async (targetId, options) => {
              const result = await session.navigateTree(targetId, {
                summarize: options?.summarize,
                customInstructions: options?.customInstructions,
                replaceInstructions: options?.replaceInstructions,
                label: options?.label,
              });
              return { cancelled: result.cancelled };
            },
            switchSession: async (sessionPath, options) => runtimeHost.switchSession(sessionPath, options),
            reload: async () => session.reload(),
          },
          shutdownHandler: () => {
            shutdownRequested = true;
            setImmediate(checkShutdownRequested);
          },
          onError: (err) => {
            emit({ type: "extension_error", extensionPath: err.extensionPath, event: err.event, error: err.error });
          },
        }),
      );
    };

    runtimeHost.setRebindSession(async () => {
      await rebindSession();
    });
    await rebindSession();

    const handleCommand = async (command) => {
      const id = command.id;
      switch (command.type) {
        case "prompt": {
          let preflightSucceeded = false;
          activeCommands++;
          void runWithSessionContext(sessionCtx, () =>
            session.prompt(command.message, {
              images: command.images,
              streamingBehavior: command.streamingBehavior,
              source: "rpc",
              preflightResult: (disposition) => {
                preflightSucceeded = true;
                emit(okResp(id, "prompt", { disposition }));
              },
            }),
          )
            .catch((e) => {
              if (!preflightSucceeded) {
                emit(errResp(id, "prompt", e instanceof Error ? e.message : String(e)));
              }
            })
            .finally(() => {
              activeCommands--;
              checkShutdownRequested();
            });
          return undefined;
        }
        case "steer": {
          const disposition = await session.steer(command.message, command.images, { source: "rpc" });
          return okResp(id, "steer", { disposition });
        }
        case "follow_up": {
          const disposition = await session.followUp(command.message, command.images, { source: "rpc" });
          return okResp(id, "follow_up", { disposition });
        }
        case "abort": {
          pgroups.reapRunning();
          await session.abort();
          return okResp(id, "abort");
        }
        case "clear_queue":
          return okResp(id, "clear_queue", session.clearQueue());
        case "new_session": {
          const options = command.parentSession ? { parentSession: command.parentSession } : undefined;
          return okResp(id, "new_session", await runtimeHost.newSession(options));
        }
        case "get_state":
          return okResp(id, "get_state", {
            model: session.model,
            thinkingLevel: session.thinkingLevel,
            isStreaming: session.isStreaming,
            isCompacting: session.isCompacting,
            steeringMode: session.steeringMode,
            followUpMode: session.followUpMode,
            sessionFile: session.sessionFile,
            sessionId: session.sessionId,
            sessionName: session.sessionName,
            autoCompactionEnabled: session.autoCompactionEnabled,
            messageCount: session.messages.length,
            pendingMessageCount: session.pendingMessageCount,
          });
        case "set_model": {
          const models = session.modelRuntime.getAvailableSnapshot();
          const chosen = models.find((m) => m.provider === command.provider && m.id === command.modelId);
          if (!chosen) return errResp(id, "set_model", `Model not found: ${command.provider}/${command.modelId}`);
          await session.setModel(chosen);
          return okResp(id, "set_model", chosen);
        }
        case "cycle_model":
          return okResp(id, "cycle_model", (await session.cycleModel()) ?? null);
        case "get_available_models":
          return okResp(id, "get_available_models", { models: session.modelRuntime.getAvailableSnapshot() });
        case "set_thinking_level":
          session.setThinkingLevel(command.level);
          return okResp(id, "set_thinking_level");
        case "cycle_thinking_level": {
          const level = session.cycleThinkingLevel();
          return okResp(id, "cycle_thinking_level", level ? { level } : null);
        }
        case "get_available_thinking_levels":
          return okResp(id, "get_available_thinking_levels", { levels: session.getAvailableThinkingLevels() });
        case "set_steering_mode":
          session.setSteeringMode(command.mode);
          return okResp(id, "set_steering_mode");
        case "set_follow_up_mode":
          session.setFollowUpMode(command.mode);
          return okResp(id, "set_follow_up_mode");
        case "compact":
          return okResp(id, "compact", await session.compact(command.customInstructions));
        case "set_auto_compaction":
          session.setAutoCompactionEnabled(command.enabled);
          return okResp(id, "set_auto_compaction");
        case "set_auto_retry":
          session.setAutoRetryEnabled(command.enabled);
          return okResp(id, "set_auto_retry");
        case "abort_retry":
          session.abortRetry();
          return okResp(id, "abort_retry");
        case "bash": {
          const eventResult = await session.extensionRunner.emitUserBash({
            type: "user_bash",
            command: command.command,
            excludeFromContext: command.excludeFromContext ?? false,
            cwd: session.sessionManager.getCwd(),
          });
          if (eventResult?.result) {
            session.recordBashResult(command.command, eventResult.result, {
              excludeFromContext: command.excludeFromContext,
            });
            return okResp(id, "bash", eventResult.result);
          }
          const result = await session.executeBash(command.command, undefined, {
            excludeFromContext: command.excludeFromContext,
            id,
            operations: eventResult?.operations ?? pgroups.operations(String(id ?? "user_bash"), "/bin/bash"),
          });
          return okResp(id, "bash", result);
        }
        case "abort_bash":
          pgroups.reapRunning();
          session.abortBash();
          return okResp(id, "abort_bash");
        case "get_session_stats":
          return okResp(id, "get_session_stats", session.getSessionStats());
        case "export_html":
          return okResp(id, "export_html", { path: await session.exportToHtml(command.outputPath) });
        case "switch_session":
          return okResp(id, "switch_session", await runtimeHost.switchSession(command.sessionPath));
        case "fork": {
          const result = await runtimeHost.fork(command.entryId);
          return okResp(id, "fork", { text: result.selectedText, cancelled: result.cancelled });
        }
        case "clone": {
          const leafId = session.sessionManager.getLeafId();
          if (!leafId) return errResp(id, "clone", "Cannot clone session: no current entry selected");
          const result = await runtimeHost.fork(leafId, { position: "at" });
          return okResp(id, "clone", { cancelled: result.cancelled });
        }
        case "get_fork_messages":
          return okResp(id, "get_fork_messages", { messages: session.getUserMessagesForForking() });
        case "get_entries": {
          const sm = session.sessionManager;
          let entries = sm.getEntries();
          if (command.since !== undefined) {
            const sinceIndex = entries.findIndex((e) => e.id === command.since);
            if (sinceIndex === -1) return errResp(id, "get_entries", `Entry not found: ${command.since}`);
            entries = entries.slice(sinceIndex + 1);
          }
          return okResp(id, "get_entries", { entries, leafId: sm.getLeafId() });
        }
        case "get_tree": {
          const sm = session.sessionManager;
          return okResp(id, "get_tree", { tree: sm.getTree(), leafId: sm.getLeafId() });
        }
        case "get_last_assistant_text":
          return okResp(id, "get_last_assistant_text", { text: session.getLastAssistantText() });
        case "set_session_name": {
          const name = String(command.name ?? "").trim();
          if (!name) return errResp(id, "set_session_name", "Session name cannot be empty");
          session.setSessionName(name);
          return okResp(id, "set_session_name");
        }
        case "get_messages":
          return okResp(id, "get_messages", { messages: session.messages });
        case "get_commands": {
          const commands = [];
          for (const cmd of session.extensionRunner.getRegisteredCommands()) {
            commands.push({
              name: cmd.invocationName,
              description: cmd.description,
              source: "extension",
              sourceInfo: cmd.sourceInfo,
            });
          }
          for (const template of session.promptTemplates) {
            commands.push({
              name: template.name,
              description: template.description,
              source: "prompt",
              sourceInfo: template.sourceInfo,
            });
          }
          for (const skill of session.resourceLoader.getSkills().skills) {
            commands.push({
              name: `skill:${skill.name}`,
              description: skill.description,
              source: "skill",
              sourceInfo: skill.sourceInfo,
            });
          }
          return okResp(id, "get_commands", { commands });
        }
        default:
          return errResp(id, command.type ?? "unknown", `Unknown command: ${command.type}`);
      }
    };

    return {
      async sendRpc(payload) {
        if (closed) return;
        if (!payload || typeof payload !== "object") return;
        if (payload.type === "extension_ui_response") {
          const pending = pendingExtensionRequests.get(payload.id);
          if (pending) {
            pendingExtensionRequests.delete(payload.id);
            pending.resolve(payload);
          }
          return;
        }
        activeCommands++;
        try {
          const response = await runWithSessionContext(sessionCtx, () => handleCommand(payload));
          if (response) emit(response);
        } finally {
          activeCommands--;
          checkShutdownRequested();
        }
      },
      setLevel(wireLevel) {
        if (closed) return;
        runWithSessionContext(sessionCtx, () => {
          sessionCtx.setLiveLevel?.(wireLevel);
        });
      },
      async close() {
        if (closed) return;
        closed = true;
        unsubscribe?.();
        unsubscribe = undefined;
        // Resolve every pending dialog as cancelled so teardown never hangs waiting for UI.
        for (const pending of [...pendingExtensionRequests.values()]) {
          try {
            pending.resolve({ cancelled: true });
          } catch {
            // ignore
          }
        }
        pendingExtensionRequests.clear();
        // Bound runtimeHost.dispose() so a stuck HTTP/MCP call cannot wedge session eviction.
        let timer;
        try {
          await Promise.race([
            runWithSessionContext(sessionCtx, () => runtimeHost.dispose()),
            new Promise((resolveTimeout) => {
              timer = setTimeout(resolveTimeout, LIMITS.disposeTimeoutMs);
              timer.unref?.();
            }),
          ]);
        } catch {
          // Best-effort teardown; still run close hooks and pgroup cleanup below.
        } finally {
          if (timer) clearTimeout(timer);
        }
        await sessionCtx.runCloseHooks();
        pgroups.reapAll();
      },
    };
  }

  return {
    openSession,
    onProcessExit() {
      killTrackedDetachedChildren();
    },
  };
}

async function main() {
  const here = dirname(fileURLToPath(import.meta.url));
  const runtimeDir = process.env.CYPHER_PI_RUNTIME_STAGE || here;
  const fromBundle = pathToFileURL(join(runtimeDir, "npm", "package.json")).href;
  const piEntry = join(runtimeDir, "pi", "dist", "index.js");

  // Bare imports resolve from the bundle's locked npm tree (matching model-service.mjs).
  registerHooks({
    resolve(specifier, context, next) {
      if (specifier === "@earendil-works/pi-coding-agent" && existsSync(piEntry)) {
        return { url: pathToFileURL(piEntry).href, shortCircuit: true };
      }
      try {
        return next(specifier, context);
      } catch (error) {
        if (
          error?.code !== "ERR_MODULE_NOT_FOUND" ||
          specifier.startsWith(".") ||
          specifier.startsWith("/") ||
          specifier.includes(":")
        ) {
          throw error;
        }
        return next(specifier, { ...context, parentURL: fromBundle });
      }
    },
  });

  // Take over stdout via Pi's output guard so no loaded package or extension can corrupt
  // the JSONL protocol stream, and silence console.* noise.
  const piDir = realpathSync(join(runtimeDir, "pi"));
  const outputGuard = await import(pathToFileURL(join(piDir, "dist", "core", "output-guard.js")).href);
  outputGuard.takeOverStdout();
  for (const name of ["log", "info", "warn", "error", "debug", "trace"]) console[name] = () => {};

  const write = (frame) => {
    outputGuard.writeRawStdout(`${JSON.stringify(frame)}\n`);
  };

  const opener = await createRealSessionOpener(runtimeDir);
  let exited = false;
  const finishExit = async (code = 0) => {
    if (exited) return;
    exited = true;
    await worker.shutdown();
    opener.onProcessExit();
    try {
      await outputGuard.flushRawStdout();
    } catch {
      // ignore flush failure on broken pipe
    }
    process.exit(code);
  };

  const worker = createWorker({
    openSession: opener.openSession,
    write,
    onShutdown: async () => {
      opener.onProcessExit();
    },
  });

  // Signal readiness only after Pi's SDK, hooks, and output guard are initialized.
  write({
    type: "ready",
    protocol: PROTOCOL_VERSION,
    pid: process.pid,
    rssBytes: process.memoryUsage().rss,
  });

  serveWorker(worker, process.stdin, () => {
    void finishExit(0);
  });

  let signalCount = 0;
  for (const signal of ["SIGTERM", "SIGINT", "SIGHUP"]) {
    process.on(signal, () => {
      signalCount++;
      if (signalCount > 1) {
        opener.onProcessExit();
        process.exit(0);
      }
      void finishExit(0);
    });
  }
}

// Through the Runtime's `current` link the entry runs under its real path.
if (process.argv[1] && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href) {
  await main();
}
