/**
 * Permission control: zones (workspace, external, sensitive), an OS sandbox
 * for AI shell commands (Landstrip), and one approval pipeline for anything
 * outside the defaults. Design: docs/design/permission-control.md.
 *
 * The built-in file tools are re-registered under their own names, built
 * from Pi's factories with filesystem operations that check every path they
 * actually touch; `bash` and the ripgrep behind `grep` run inside Landstrip
 * with a policy compiled per launch. They are defined once, for both
 * runtimes, in `../tools/checked-tools.ts` and registered here through the
 * shared module's Pi adapter (`../tools/pi.ts`, docs/design/runtimes.md
 * §6.1). The chat's level comes from Cypher's per-chat sandbox setting
 * (`CYPHER_PERMISSION_LEVEL`), and follows it when the owner changes it
 * mid-run (policy/level.ts). At Full access nothing is sandboxed or
 * reviewed, but the floor still asks the owner.
 *
 * On unless `permissions.json` says `"enabled": false` (Settings →
 * Permissions; `permissionControlEnabled`). While off the extension registers nothing and Pi's own tools
 * run. The switch is read when Pi starts, so it applies from the next run.
 *
 * On a host where Landstrip cannot sandbox (Linux without Landlock), the
 * extension stands down: tools run as they would without it, and the chat is
 * told once.
 *
 * The decisions are made by the runtime-neutral library in `../policy/`; this
 * file is its Pi adapter (docs/design/runtimes.md §5.1): it builds the
 * library's hosts (policy/host.ts) from Pi's `ExtensionContext` — the chat's
 * (`piChatHost`: session entries, transcript, the engine's owner words and
 * level) and each call's (`piRequestHost`: dialog, branch, judge model, abort)
 * — and wires Pi's tools and events to the library's entry points.
 */

import { constants, existsSync } from "node:fs";
import * as nodeFs from "node:fs/promises";
import { pathToFileURL } from "node:url";
import { getAgentDir } from "@earendil-works/pi-coding-agent";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { patchOps, Permissions, toolOverride } from "../policy/core.ts";
import type { ChatHost, RequestHost } from "../policy/host.ts";
import { permissionControlEnabled, ACCESS_ENV, accessName } from "../policy/config.ts";
import { piRipgrepFetch } from "../policy/discover.ts";
import { OWNER_WORDS_ENV, parseOwnerWords } from "../policy/explicit.ts";
import { SEED_ENV } from "../policy/grants.ts";
import { piHelperModels } from "../features/claude-one-off.ts";
import { checkedTools, OWN_TOOLS, waitTool } from "../tools/checked-tools.ts";
import type { CheckedChat } from "../tools/checked-tools.ts";
import { registerPiTools } from "../tools/pi.ts";
import { currentSessionContext, installSessionFsHook, sessionEnv } from "../session-context.ts";

const APPLY_PATCH = "apply_patch";
export { OWN_TOOLS };

export default function cypherPermissions(pi: ExtensionAPI): void {
  const sessionCtx = currentSessionContext();
  const agentDir = sessionCtx?.agentDir ?? getAgentDir();
  if (!permissionControlEnabled(agentDir)) {
    // Permission control is off so Pi's built-in file/shell tools run directly,
    // but `wait` is Cypher's own tool (Pi has no built-in equivalent) and still registers unchecked.
    const shellSettings = () => {
      const settings = pi.getSettings() as { shellPath?: string; shellCommandPrefix?: string };
      const shell = settings.shellPath && existsSync(settings.shellPath) ? settings.shellPath : existsSync("/bin/bash") ? "/bin/bash" : "bash";
      return { shellPath: settings.shellPath, commandPrefix: settings.shellCommandPrefix, shell };
    };
    const unchecked = { enforcing: false, floorOnly: false, syncLevel: async () => {} } as unknown as Permissions;
    registerPiTools(pi, [waitTool()], (ctx): CheckedChat => ({
      cwd: ctx.cwd,
      permissions: () => unchecked,
      request: () => ({ cwd: ctx.cwd, hasUI: ctx.hasUI, ui: ctx.ui, branch: () => ctx.sessionManager.getBranch(), abort: () => ctx.abort() }) as unknown as RequestHost,
      branch: () => ctx.sessionManager.getBranch(),
      shell: shellSettings,
      factoryContext: ctx,
    }));
    return;
  }
  const env = sessionEnv(sessionCtx);
  installPermissions(
    pi,
    (ctx) =>
      new Permissions({
        agentDir,
        chatId: env.CYPHER_CHAT_ID || undefined,
        cwd: ctx.cwd,
        levelEnv: env.CYPHER_PERMISSION_LEVEL,
        ...(sessionCtx?.permissionLevelFile ? { levelFile: sessionCtx.permissionLevelFile } : {}),
        botId: env.CYPHER_BOT_ID || undefined,
        botName: env.CYPHER_BOT_NAME || undefined,
        access: accessName(env[ACCESS_ENV]),
        taskId: env.CYPHER_TASK_ID || undefined,
        ...(sessionCtx ? { permissionSeed: env[SEED_ENV] || undefined } : {}),
        // What the owner wrote, as the engine knows it (agent-written briefs and steering left out).
        ownerWords: parseOwnerWords(env[OWNER_WORDS_ENV]),
        // A fresh agent dir gets Pi's ripgrep before the first sensitive-file index.
        fetchRipgrep: piRipgrepFetch(sessionCtx?.packageDir ?? env.PI_PACKAGE_DIR),
      }),
  );
}

/**
 * The Pi adapter itself: the checked tools, the `tool_call` gate for every
 * other tool, the fs hook, events and commands, around the chat's one
 * `Permissions` (made by `create` on first use). The default export passes
 * the one this process's environment describes; the parity suite
 * (tools/policy-calls.staged.test.mjs) passes the replay machine's.
 */
export function installPermissions(pi: ExtensionAPI, create: (ctx: { cwd: string }) => Permissions): void {
  const sessionCtx = currentSessionContext();
  let permissions: Permissions | undefined;
  let pendingLiveLevel: string | undefined;

  if (sessionCtx) {
    sessionCtx.setLiveLevel = (wireLevel: string) => {
      if (permissions) permissions.applyLiveLevel(wireLevel);
      else pendingLiveLevel = wireLevel;
    };
  }

  const state = (ctx: { cwd: string; sessionManager?: ExtensionContext["sessionManager"] }): Permissions => {
    if (!permissions) {
      permissions = create(ctx);
      permissions.useHost(piChatHost(ctx));
      permissions.reload(ctx.cwd, ctx.sessionManager?.getBranch() ?? []);
      if (pendingLiveLevel) {
        permissions.applyLiveLevel(pendingLiveLevel);
        pendingLiveLevel = undefined;
      }
    }
    return permissions;
  };

  /** The chat's host on Pi (policy/host.ts `ChatHost`). */
  const piChatHost = (ctx: { sessionManager?: ExtensionContext["sessionManager"] }): ChatHost => ({
    appendEntry: (type, data) => pi.appendEntry(type, data),
    // The chat's own transcript: what its tools wrote is this task's (code it runs is read, core.ts `taskWrote`).
    transcript: () => ctx.sessionManager?.getBranch() ?? [],
    ownerWordsNow,
    levelNow,
  });

  /**
   * The owner's words as the engine knows them now (its `OwnerWords` call
   * on the agent socket). This process outlives the turn it was started
   * for: a message the owner sent since is routed into it, and is not in
   * the environment it started with. Undefined when the engine can't be
   * asked (no Cypher, an older one): the words it started with stand.
   */
  const ownerWordsNow = async () => {
    const env = sessionEnv(sessionCtx);
    const chatId = env.CYPHER_CHAT_ID;
    const module = env.CYPHER_ENGINE_CLIENT_MODULE;
    const socketPath = env.CYPHER_ENGINE_SOCKET;
    if (!chatId || !module) return undefined;
    let client: { call(method: string, params?: unknown, options?: { timeoutMs?: number }): Promise<{ words?: unknown } | undefined>; close(): void } | undefined;
    try {
      const { connectEngine } = await import(pathToFileURL(module).href);
      client = await connectEngine({ ...(socketPath ? { socketPath } : {}), timeoutMs: 2000 });
      const reply = await client!.call("OwnerWords", { chatId }, { timeoutMs: 3000 });
      return reply?.words ? parseOwnerWords(JSON.stringify(reply.words)) : undefined;
    } catch {
      return undefined;
    } finally {
      client?.close();
    }
  };

  /**
   * The level the engine holds this run to now (its `PermissionLevel` call on the agent socket), asked when
   * the chat's level file changed. Undefined when the engine can't be asked: no higher level is taken.
   */
  const levelNow = async () => {
    const env = sessionEnv(sessionCtx);
    const chatId = env.CYPHER_CHAT_ID;
    const module = env.CYPHER_ENGINE_CLIENT_MODULE;
    const socketPath = env.CYPHER_ENGINE_SOCKET;
    if (!chatId || !module) return undefined;
    let client: { call(method: string, params?: unknown, options?: { timeoutMs?: number }): Promise<{ level?: unknown } | undefined>; close(): void } | undefined;
    try {
      const { connectEngine } = await import(pathToFileURL(module).href);
      client = await connectEngine({ ...(socketPath ? { socketPath } : {}), timeoutMs: 2000 });
      const reply = await client!.call("PermissionLevel", { chatId }, { timeoutMs: 3000 });
      return typeof reply?.level === "string" ? reply.level : undefined;
    } catch {
      return undefined;
    } finally {
      client?.close();
    }
  };

  /** One call's host, after the turn is brought up to date. */
  const requestContext = (ctx: ExtensionContext, signal: AbortSignal | undefined, toolCallId?: string): RequestHost => {
    // A task grant lasts until the user's next message.
    permissions?.setTurn(ctx.sessionManager.getBranch());
    return piRequestHost(ctx, signal, toolCallId);
  };

  /** One call's host on Pi (policy/host.ts `RequestHost`). */
  const piRequestHost = (ctx: ExtensionContext, signal: AbortSignal | undefined, toolCallId?: string): RequestHost => ({
    toolCallId,
    cwd: ctx.cwd,
    hasUI: ctx.hasUI,
    requester: { runtime: "Pi", ...(typeof (ctx.model as { id?: unknown } | undefined)?.id === "string" ? { model: (ctx.model as { id: string }).id } : {}) },
    ui: ctx.ui,
    signal: signal ?? ctx.signal,
    branch: () => ctx.sessionManager.getBranch(),
    abort: () => ctx.abort(),
    complete: async (system, prompt, completionSignal) => {
      const configured = permissions?.config.judge.model;
      // Pi's registry, and a Claude-subscription judge model (`claude-bridge/<id>`) as a
      // one-off Claude Code query: Pi has no provider of its own for it (§15.14).
      const models = piHelperModels(() => ctx.modelRegistry as never);
      let model: any = ctx.model;
      if (configured) {
        const slash = configured.indexOf("/");
        if (slash > 0) model = models.find(configured.slice(0, slash), configured.slice(slash + 1)) ?? model;
      }
      if (!model) return undefined;
      const stream = models.stream(
        model,
        { systemPrompt: system, messages: [{ role: "user", content: prompt, timestamp: Date.now() }] } as never,
        // A one-off call, never part of the chat's own session.
        { signal: completionSignal, cacheRetention: "none" } as never,
      ) as any;
      for await (const _event of stream) {
        // Drained for the result.
      }
      const result = await stream.result();
      if (result.stopReason === "aborted") return undefined;
      if (result.stopReason === "error") throw new Error(result.errorMessage || "The model stopped with an error.");
      return result.content
        .filter((part: { type: string }) => part.type === "text")
        .map((part: { type: string; text?: string }) => part.text ?? "")
        .join("");
    },
  });

  const shellSettings = () => {
    const settings = pi.getSettings() as { shellPath?: string; shellCommandPrefix?: string };
    const shell = settings.shellPath && existsSync(settings.shellPath) ? settings.shellPath : existsSync("/bin/bash") ? "/bin/bash" : "bash";
    return { shellPath: settings.shellPath, commandPrefix: settings.shellCommandPrefix, shell };
  };

  // --- The checked tools (tools/checked-tools.ts), registered through the Pi adapter -------

  registerPiTools(pi, checkedTools(), (ctx): CheckedChat => ({
    cwd: ctx.cwd,
    permissions: () => state(ctx),
    request: (signal, toolCallId) => requestContext(ctx, signal, toolCallId),
    branch: () => ctx.sessionManager.getBranch(),
    shell: shellSettings,
    factoryContext: ctx,
    ...(sessionCtx?.pgroups ? { bashOperations: (toolUseId: string) => sessionCtx.pgroups!.operations(toolUseId, shellSettings().shell) } : {}),
  }));

  // --- apply_patch (pi-codex-tools) and other tools ----------------------------------

  const inflightKey = (id: string) => `call:${id}`;

  installSessionFsHook(sessionCtx, {
    open: async (path: string, flags?: number | string, mode?: number) => {
      const st = permissions;
      if (!st || !st.enforcing) return nodeFs.open(path, flags as number, mode);
      const numeric = typeof flags === "number" ? flags : flags && flags !== "r" ? constants.O_WRONLY : constants.O_RDONLY;
      const writes = (numeric & (constants.O_WRONLY | constants.O_RDWR | constants.O_CREAT)) !== 0;
      const canonical = st.assert(writes ? "write" : "read", path, undefined);
      return nodeFs.open(canonical, flags as number, mode);
    },
    writeFile: async (path: string, data: string | Buffer, options?: unknown) => {
      const st = permissions;
      const canonical = st && st.enforcing ? st.assert("write", path, undefined) : path;
      return nodeFs.writeFile(canonical, data, options as never);
    },
    mkdir: async (path: string, options?: unknown) => {
      const st = permissions;
      if (st && st.enforcing) {
        let covered = false;
        for (const approved of st.inflight.values()) if (approved.coversParentOf(st.paths.canonical(path, st.currentCwd))) covered = true;
        if (!covered) st.assert("write", path, undefined);
      }
      return nodeFs.mkdir(path, options as never);
    },
    unlink: async (path: string) => {
      const st = permissions;
      const canonical = st && st.enforcing ? st.assert("write", path, undefined) : path;
      return nodeFs.unlink(canonical);
    },
  });

  pi.on("session_start", async (_event, ctx) => {
    const st = state(ctx);
    st.reload(ctx.cwd, ctx.sessionManager.getBranch());
    st.noticeUnavailable(ctx.sessionManager.getBranch(), ctx.ui);
    if (!st.enforcing) return;
    // Once: rules from before risk tiers that no longer help.
    const migrated = st.migrateRules();
    if (migrated?.removed.length) {
      ctx.ui.notify(
        [
          "Permission control now asks only about dangerous commands; inspections run on their own and local work is approved once per project.",
          `Removed ${migrated.removed.length} saved command rule(s) (backup: ${migrated.backup}):`,
          ...migrated.removed.map((item) => `  ${item.rule} — ${item.why}`),
        ].join("\n"),
        "info",
      );
    }
  });

  pi.on("tool_call", async (event, ctx) => {
    if (OWN_TOOLS.has(event.toolName)) return undefined;
    const st = state(ctx);
    await st.syncLevel();
    const patchRequests = () => {
      const input = event.input as { input?: string; patch?: string };
      const patch = typeof input.input === "string" ? input.input : typeof input.patch === "string" ? input.patch : "";
      return patchOps(patch).map(({ path, op }) => ({ capability: "write" as const, path, diff: patch.slice(0, 4000), ...(op ? { op } : {}) }));
    };
    if (!st.enforcing) {
      if (!st.floorOnly) return undefined;
      const context = requestContext(ctx, undefined, event.toolCallId);
      const held = event.toolName === APPLY_PATCH ? await st.fullAccessFiles(patchRequests(), { tool: APPLY_PATCH, toolCallId: event.toolCallId }, context) : await st.fullAccessTool(event.toolName, event.input, context);
      return held.ok ? undefined : { block: true, reason: held.reason, terminate: held.abort };
    }
    if (event.toolName === APPLY_PATCH) {
      const requests = patchRequests();
      const auth = await st.authorize(requests, { tool: APPLY_PATCH, toolCallId: event.toolCallId }, requestContext(ctx, undefined, event.toolCallId));
      if (!auth.ok) return { block: true, reason: auth.reason, terminate: auth.abort };
      st.inflight.set(inflightKey(event.toolCallId), auth.approved);
      return undefined;
    }
    // MCP and other extension tools: a tool-level decision.
    const mcp = event.toolName.match(/^mcp__(.+?)__(.+)$/);
    const decision = toolOverride(st.config, event.toolName, mcp?.[1]);
    // Allowed by its setting: the owner's denials and the floor first (round 6, W1).
    const held = decision === "allow" ? await st.gateTool("tool:setting", event.toolName, event.input) : undefined;
    if (decision === "allow" && !held) return undefined;
    if (decision === "deny") return { block: true, reason: `Permission denied: the ${event.toolName} tool is disabled by the permission settings.` };
    const outcome = await st.requestToolUse(event.toolName, event.input, requestContext(ctx, undefined, event.toolCallId), held ? { held } : {});
    if (!outcome.ok) return { block: true, reason: outcome.reason, terminate: outcome.abort };
    return undefined;
  });

  pi.on("tool_execution_end", async (event) => {
    permissions?.inflight.delete(inflightKey(event.toolCallId));
  });

  pi.on("session_shutdown", async () => {
    await permissions?.stopProxy();
  });

  // --- Commands ----------------------------------------------------------------------

  pi.registerCommand("perm", {
    description: "Show permission control status: level, project folders, approval modes, grants",
    handler: async (_args, ctx) => {
      const st = state(ctx);
      st.reload(ctx.cwd, ctx.sessionManager.getBranch());
      ctx.ui.notify(st.statusText(), st.status.available ? "info" : "warning");
    },
  });

  pi.registerCommand("perm-grants", {
    description: "List this chat's permission grants; `/perm-grants revoke <id>` or `/perm-grants clear` removes them",
    handler: async (args, ctx) => {
      const st = state(ctx);
      const [action, id] = (args ?? "").trim().split(/\s+/);
      if (action === "revoke" && id) {
        const grant = st.revoke(id);
        ctx.ui.notify(grant ? `Revoked ${id}` : `No grant ${id}`, grant ? "info" : "warning");
        return;
      }
      if (action === "clear") {
        for (const grant of [...st.grants.all()]) st.revoke(grant.id);
        ctx.ui.notify("All grants for this chat were revoked.", "info");
        return;
      }
      ctx.ui.notify(st.grantsText(), "info");
    },
  });

  pi.registerCommand("perm-root", {
    description: "Add or remove an extra project folder for this chat: /perm-root add|remove <path>",
    handler: async (args, ctx) => {
      const st = state(ctx);
      const [action, ...rest] = (args ?? "").trim().split(/\s+/);
      const target = rest.join(" ");
      if ((action !== "add" && action !== "remove") || !target) {
        ctx.ui.notify(`Project folders:\n${st.roots.join("\n")}\n\nUsage: /perm-root add|remove <path>`, "info");
        return;
      }
      const canonical = st.paths.canonical(target, ctx.cwd);
      if (action === "add") {
        // A slash command is typed by the user, so it is itself the approval.
        st.addRoot(canonical);
      } else {
        st.removeRoot(canonical);
      }
      st.reload(ctx.cwd, ctx.sessionManager.getBranch());
      ctx.ui.notify(`Project folders:\n${st.roots.join("\n")}`, "info");
    },
  });

  pi.registerCommand("perm-log", {
    description: "Show this chat's recent permission decisions; `/perm-log --stats` counts questions by tier and reason over 7 days",
    handler: async (args, ctx) => {
      const st = state(ctx);
      if ((args ?? "").trim() === "--stats") {
        ctx.ui.notify(st.audit.stats(), "info");
        return;
      }
      const records = st.audit.recent(20);
      ctx.ui.notify(
        records.length
          ? records
              .map((record) => `${record.time?.slice(11, 19) ?? ""} ${record.decision} by ${record.decidedBy}: ${record.tool ?? ""} ${record.capability ?? ""} ${(record.paths ?? []).join(", ")}${record.reason ? ` — ${record.reason}` : ""}`)
              .join("\n")
          : "No permission decisions recorded for this chat yet.",
        "info",
      );
    },
  });
}
