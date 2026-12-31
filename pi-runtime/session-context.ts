/**
 * Per-session execution context for the shared multiplexed Pi worker (`pi-worker.mjs`).
 *
 * Pi loads TypeScript extensions via `jiti` with `moduleCache: false`, so native ESM
 * (`pi-worker.mjs`) and each extension load get distinct module instances of this file.
 * Storing the `AsyncLocalStorage` singleton on `globalThis[SESSION_CONTEXT_SYMBOL]` keeps
 * the worker, every `jiti`-loaded runtime extension, and app-bundled extensions
 * (`bot-tools.ts`, `memory.ts`, `engine-client.mjs`) on the exact same store with zero
 * cross-module version coupling.
 *
 * Outside the shared worker (standalone `pi --mode rpc`, unit tests, Claude/Agy drivers),
 * `currentSessionContext()` returns `undefined` and every helper falls back seamlessly to
 * `process.env` / `globalThis`.
 */
import { AsyncLocalStorage } from "node:async_hooks";
import * as nodeFs from "node:fs/promises";

/** Global registry key for the shared `AsyncLocalStorage<PiSessionContext>` instance. */
export const SESSION_CONTEXT_SYMBOL = Symbol.for("cypher.pi.sessionContext.v1");
/** Global key consulted by `pi-codex-tools`'s patched `apply_patch`. */
export const FS_HOOK_SYMBOL = Symbol.for("cypher.permissions.fs");
/** Internal marker proving `globalThis[FS_HOOK_SYMBOL]` is our ALS dispatcher. */
const FS_HOOK_DISPATCHER_SYMBOL = Symbol.for("cypher.permissions.fs.dispatcher.v1");

/**
 * Env vars owned by one chat/run: stripped from worker `process.env` inside a session's
 * isolated env view so a session can never inherit another session's or the host's values.
 */
export const PER_SESSION_ENV_KEYS = [
  "CYPHER_CHAT_ID",
  "CYPHER_TASK_ID",
  "CYPHER_PERMISSION_LEVEL",
  "CYPHER_OWNER_WORDS",
  "CYPHER_PERMISSION_SEED",
  "CYPHER_FAST_MODE",
  "CYPHER_SUBAGENT_ACCESS",
  "CYPHER_SUBAGENT_BRIDGE",
  "CYPHER_ENGINE_SOCKET",
  "CYPHER_ENGINE_CLIENT_MODULE",
  "CYPHER_BOT_ID",
  "CYPHER_BOT_NAME",
  "CYPHER_BOT_WORKSPACE_ROOTS",
  "CYPHER_MEMORY",
  "CYPHER_DESKTOP_CONTROL",
  "CYPHER_DESKTOP_GRANT",
  "CYPHER_DESKTOP_GRANT_FD",
  "CYPHER_DESKTOP_IMAGE_WINDOW",
  "PI_SUBAGENT_ROLE",
  "PI_SUBAGENT_CHANNEL_ROOT",
  "PI_SUBAGENT_RUN_ID",
  "PI_SUBAGENT_AGENT",
  "PI_SUBAGENT_CHILD_INDEX",
  "PI_CODING_AGENT_DIR",
  "PI_PACKAGE_DIR",
] as const;

/** Pi's per-command session metadata vars computed by `bash.js` from `ExtensionContext`. */
const PI_BASH_CONTEXT_ENV_KEYS = [
  "PI_SESSION_ID",
  "PI_SESSION_FILE",
  "PI_PROVIDER",
  "PI_MODEL",
  "PI_REASONING_LEVEL",
] as const;

export interface FsHook {
  open(path: string, flags?: number | string, mode?: number): Promise<unknown>;
  writeFile(path: string, data: string | Buffer, options?: unknown): Promise<unknown>;
  mkdir(path: string, options?: unknown): Promise<unknown>;
  unlink(path: string): Promise<unknown>;
}

export interface SessionProcessGroupsLike {
  operations(toolUseId: string, shell: string): unknown;
  groups(): number[];
  background(): number[];
  reapRunning(): unknown[];
  reapAll(): unknown[];
  hasBackgroundActivity(): boolean;
}

export interface SessionContextInit {
  sessionKey: string;
  cwd: string;
  agentDir: string;
  packageDir?: string;
  env?: Record<string, string | undefined>;
  desktopGrant?: string;
  hasToolAllowlist?: boolean;
  lockedTools?: readonly string[];
  mcpEnabled?: boolean;
  permissionLevelFile?: string;
  pgroups?: SessionProcessGroupsLike;
  onBackgroundActivity?: (active: boolean) => void;
}

export interface PiSessionContext {
  readonly sessionKey: string;
  readonly cwd: string;
  readonly agentDir: string;
  readonly packageDir: string | undefined;
  readonly chatId: string | undefined;
  readonly taskId: string | undefined;
  readonly permissionLevel: string | undefined;
  readonly permissionLevelFile: string | undefined;
  readonly ownerWords: string | undefined;
  readonly permissionSeed: string | undefined;
  readonly fastMode: string | undefined;
  readonly subagentAccess: string | undefined;
  readonly engineSocket: string | undefined;
  readonly engineClientModule: string | undefined;
  readonly botId: string | undefined;
  readonly botName: string | undefined;
  readonly botWorkspaceRoots: string | undefined;
  readonly memoryEnabled: boolean;
  readonly desktopControlEnabled: boolean;
  readonly desktopGrant?: string;
  readonly desktopControlMode: "direct" | "run" | undefined;
  readonly desktopImageWindow: number | undefined;
  readonly mcpEnabled: boolean;
  readonly lockedTools: readonly string[] | undefined;
  readonly hasToolAllowlist: boolean;
  /** Full isolated env view for this session (worker ambient env minus per-session keys + this session's env). */
  readonly env: Readonly<Record<string, string | undefined>>;
  /** Explicit per-session env overlay passed on `open` (used to isolate bash child env). */
  readonly sessionEnvOverlay: Readonly<Record<string, string>>;
  /** Per-session FS_HOOK target for `pi-codex-tools`'s `apply_patch`. */
  fsHook: FsHook | undefined;
  /** Per-session detached bash process group tracker (`session-pgroups.ts`). */
  pgroups: SessionProcessGroupsLike | undefined;
  /** Live permission level updater registered by `cypher-permissions.ts`. */
  setLiveLevel: ((wireLevel: string) => void) | undefined;
  /** Per-session mutable state for `features/translation.ts`. */
  translationState: Record<string, unknown> | undefined;
  /** Per-session active reply waiters for `tools/subagent-messages.ts`. */
  readonly activeReplyWaits: Set<string>;
  /** Register a cleanup hook invoked when the worker closes this session. */
  onClose(fn: () => void | Promise<void>): void;
  /** Run and clear all registered close hooks. */
  runCloseHooks(): Promise<void>;
  /** Update background activity from a named source (e.g. "bash", "subagents"). */
  setBackgroundActivity(source: string, active: boolean): void;
  /** Whether any named source currently reports background activity. */
  hasBackgroundActivity(): boolean;
}

/** Shared `AsyncLocalStorage<PiSessionContext>` across native ESM and `jiti` module graphs. */
export function sessionStorage(): AsyncLocalStorage<PiSessionContext> {
  const globalStore = globalThis as Record<symbol, unknown>;
  let storage = globalStore[SESSION_CONTEXT_SYMBOL] as AsyncLocalStorage<PiSessionContext> | undefined;
  if (!storage) {
    storage = new AsyncLocalStorage<PiSessionContext>();
    globalStore[SESSION_CONTEXT_SYMBOL] = storage;
  }
  return storage;
}

/** Current session context inside a multiplexed Pi worker, or `undefined` standalone. */
export function currentSessionContext(): PiSessionContext | undefined {
  return sessionStorage().getStore();
}

/** Run `fn` with `ctx` bound as the active session context across all async continuations. */
export function runWithSessionContext<T>(ctx: PiSessionContext, fn: () => T): T {
  return sessionStorage().run(ctx, fn);
}

/**
 * The effective environment for the active session, or `process.env` when running standalone.
 * Inside a worker session, per-session keys never fall through to worker `process.env`.
 */
export function sessionEnv(ctx?: PiSessionContext): NodeJS.ProcessEnv {
  const resolved = ctx ?? currentSessionContext();
  return (resolved ? resolved.env : process.env) as NodeJS.ProcessEnv;
}

/**
 * Build a child `bash` environment from Pi's `spawnHook` base env (`getShellEnv()` + Pi's
 * `PI_SESSION_*`/`PI_MODEL` vars), scrubbing any ambient per-session keys and overlaying
 * only the active session's env. Standalone runs return `baseEnv` untouched.
 */
export function overlaySessionBashEnv(baseEnv: NodeJS.ProcessEnv, ctx?: PiSessionContext): NodeJS.ProcessEnv {
  const resolved = ctx ?? currentSessionContext();
  if (!resolved) {
    const out = { ...baseEnv };
    delete out.CYPHER_DESKTOP_GRANT;
    delete out.CYPHER_DESKTOP_GRANT_FD;
    return out;
  }
  const out: NodeJS.ProcessEnv = { ...baseEnv };
  for (const key of PER_SESSION_ENV_KEYS) delete out[key];
  for (const key of Object.keys(out)) {
    if (key.startsWith("PI_ASK_USER_")) delete out[key];
  }
  for (const [key, value] of Object.entries(resolved.sessionEnvOverlay)) {
    out[key] = value;
  }
  for (const key of PI_BASH_CONTEXT_ENV_KEYS) {
    if (baseEnv[key] !== undefined) out[key] = baseEnv[key];
  }
  return out;
}

/** Construct an isolated per-session context for one multiplexed worker session. */
export function createSessionContext(init: SessionContextInit): PiSessionContext {
  const overlay: Record<string, string> = {};
  if (init.env) {
    for (const [key, value] of Object.entries(init.env)) {
      if (typeof value === "string") overlay[key] = value;
    }
  }
  delete overlay.CYPHER_DESKTOP_GRANT;
  delete overlay.CYPHER_DESKTOP_GRANT_FD;
  overlay.PI_CODING_AGENT_DIR = init.agentDir;
  if (init.packageDir) overlay.PI_PACKAGE_DIR = init.packageDir;

  const env: Record<string, string | undefined> = { ...process.env };
  for (const key of PER_SESSION_ENV_KEYS) delete env[key];
  for (const key of Object.keys(env)) {
    if (key.startsWith("PI_ASK_USER_")) delete env[key];
  }
  for (const [key, value] of Object.entries(overlay)) {
    env[key] = value;
  }

  const nonEmpty = (value: string | undefined): string | undefined => (value && value.length > 0 ? value : undefined);
  const desktopControlRaw = nonEmpty(overlay.CYPHER_DESKTOP_CONTROL);
  const desktopControlMode: "direct" | "run" | undefined = desktopControlRaw
    ? desktopControlRaw.trim().toLowerCase() === "run"
      ? "run"
      : "direct"
    : undefined;
  const desktopImageWindowRaw = nonEmpty(overlay.CYPHER_DESKTOP_IMAGE_WINDOW);
  const desktopImageWindowParsed = desktopImageWindowRaw !== undefined ? Number(desktopImageWindowRaw.trim()) : Number.NaN;
  const desktopImageWindow =
    Number.isFinite(desktopImageWindowParsed) && desktopImageWindowParsed >= 0
      ? Math.floor(desktopImageWindowParsed)
      : undefined;
  const closeHooks: Array<() => void | Promise<void>> = [];
  const bgSources = new Set<string>();
  let lastBgActive = false;

  const ctx: PiSessionContext = {
    sessionKey: init.sessionKey,
    cwd: init.cwd,
    agentDir: init.agentDir,
    packageDir: init.packageDir ?? nonEmpty(overlay.PI_PACKAGE_DIR),
    chatId: nonEmpty(overlay.CYPHER_CHAT_ID),
    taskId: nonEmpty(overlay.CYPHER_TASK_ID),
    permissionLevel: nonEmpty(overlay.CYPHER_PERMISSION_LEVEL),
    permissionLevelFile: init.permissionLevelFile,
    ownerWords: nonEmpty(overlay.CYPHER_OWNER_WORDS),
    permissionSeed: nonEmpty(overlay.CYPHER_PERMISSION_SEED),
    fastMode: nonEmpty(overlay.CYPHER_FAST_MODE),
    subagentAccess: nonEmpty(overlay.CYPHER_SUBAGENT_ACCESS),
    engineSocket: nonEmpty(overlay.CYPHER_ENGINE_SOCKET),
    engineClientModule: nonEmpty(overlay.CYPHER_ENGINE_CLIENT_MODULE),
    botId: nonEmpty(overlay.CYPHER_BOT_ID),
    botName: nonEmpty(overlay.CYPHER_BOT_NAME),
    botWorkspaceRoots: overlay.CYPHER_BOT_WORKSPACE_ROOTS,
    memoryEnabled: Boolean(nonEmpty(overlay.CYPHER_MEMORY)),
    desktopControlEnabled: Boolean(desktopControlRaw),
    desktopGrant: desktopControlRaw ? init.desktopGrant : undefined,
    desktopControlMode,
    desktopImageWindow,
    mcpEnabled: init.mcpEnabled ?? true,
    lockedTools: init.lockedTools ? [...init.lockedTools] : undefined,
    hasToolAllowlist: Boolean(init.hasToolAllowlist),
    env: Object.freeze(env),
    sessionEnvOverlay: Object.freeze(overlay),
    fsHook: undefined,
    pgroups: init.pgroups,
    setLiveLevel: undefined,
    translationState: undefined,
    activeReplyWaits: new Set<string>(),
    onClose(fn) {
      closeHooks.push(fn);
    },
    async runCloseHooks() {
      const hooks = closeHooks.splice(0, closeHooks.length);
      for (const hook of hooks) {
        try {
          await hook();
        } catch {
          // Every close hook runs even if one fails.
        }
      }
      ctx.fsHook = undefined;
      ctx.setLiveLevel = undefined;
      if (bgSources.size > 0) {
        bgSources.clear();
        if (lastBgActive) {
          lastBgActive = false;
          init.onBackgroundActivity?.(false);
        }
      }
    },
    setBackgroundActivity(source, active) {
      if (active) bgSources.add(source);
      else bgSources.delete(source);
      const next = bgSources.size > 0;
      if (next === lastBgActive) return;
      lastBgActive = next;
      init.onBackgroundActivity?.(next);
    },
    hasBackgroundActivity() {
      return bgSources.size > 0;
    },
  };
  return ctx;
}

/**
 * Install the `apply_patch` filesystem hook (`FS_HOOK_SYMBOL`):
 * - Standalone (`ctx === undefined`): writes `hook` directly onto `globalThis[FS_HOOK_SYMBOL]`
 *   for exact legacy behavior.
 * - Multiplexed worker (`ctx !== undefined`): binds `hook` to `ctx.fsHook` and installs one
 *   shared ALS-routing dispatcher on `globalThis[FS_HOOK_SYMBOL]` so concurrent sessions never
 *   overwrite or observe each other's permission state.
 */
export function installSessionFsHook(ctx: PiSessionContext | undefined, hook: FsHook): void {
  const globalStore = globalThis as Record<symbol, unknown>;
  if (!ctx) {
    globalStore[FS_HOOK_SYMBOL] = hook;
    return;
  }
  ctx.fsHook = hook;
  ctx.onClose(() => {
    if (ctx.fsHook === hook) ctx.fsHook = undefined;
  });
  if (globalStore[FS_HOOK_DISPATCHER_SYMBOL] === true && globalStore[FS_HOOK_SYMBOL]) return;
  const storage = sessionStorage();
  const dispatcher: FsHook = {
    open(path, flags, mode) {
      const active = storage.getStore()?.fsHook;
      return active ? active.open(path, flags, mode) : nodeFs.open(path, flags as number, mode);
    },
    writeFile(path, data, options) {
      const active = storage.getStore()?.fsHook;
      return active ? active.writeFile(path, data, options) : nodeFs.writeFile(path, data, options as never);
    },
    mkdir(path, options) {
      const active = storage.getStore()?.fsHook;
      return active ? active.mkdir(path, options) : nodeFs.mkdir(path, options as never);
    },
    unlink(path) {
      const active = storage.getStore()?.fsHook;
      return active ? active.unlink(path) : nodeFs.unlink(path);
    },
  };
  globalStore[FS_HOOK_SYMBOL] = dispatcher;
  globalStore[FS_HOOK_DISPATCHER_SYMBOL] = true;
}
