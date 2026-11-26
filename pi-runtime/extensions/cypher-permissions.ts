/**
 * Permission control: zones (workspace, external, sensitive), an OS sandbox
 * for AI shell commands (Landstrip), and one approval pipeline for anything
 * outside the defaults. Design: docs/design/permission-control.md.
 *
 * The built-in file tools are re-registered under their own names, built
 * from Pi's factories with filesystem operations that check every path they
 * actually touch; `bash` and the ripgrep behind `grep` run inside Landstrip
 * with a policy compiled per launch. The chat's level comes from Cypher's
 * per-chat sandbox setting (`CYPHER_PERMISSION_LEVEL`), and follows it when the
 * owner changes it mid-run (policy/level.ts). At Full access
 * nothing is sandboxed or reviewed, but the floor still asks the owner.
 *
 * Off unless `permissions.json` says `"enabled": true` (Settings →
 * Permissions). While off the extension registers nothing and Pi's own tools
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

import { constants, existsSync, statSync } from "node:fs";
import * as nodeFs from "node:fs/promises";
import { relative } from "node:path";
import { pathToFileURL } from "node:url";
import {
  createBashToolDefinition,
  createEditToolDefinition,
  createFindToolDefinition,
  createGrepToolDefinition,
  createLsToolDefinition,
  createReadToolDefinition,
  createWriteToolDefinition,
  getAgentDir,
} from "@earendil-works/pi-coding-agent";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import {
  Approved,
  checkedAccess,
  checkedImageType,
  checkedMkdir,
  checkedReaddir,
  checkedReadFile,
  checkedWriteFile,
  patchOps,
  PermissionDenied,
  Permissions,
  toolOverride,
} from "../policy/core.ts";
import type { AccessRequest, PermissionRecord } from "../policy/core.ts";
import type { ChatHost, RequestHost } from "../policy/host.ts";
import { DENIAL_TEXT, parseDenials, scrubEnv, wrapCommand, writePolicyFile } from "../policy/sandbox.ts";
import { isUnder } from "../policy/paths.ts";
import { permissionControlEnabled } from "../policy/config.ts";
import { describePattern } from "../policy/commands.ts";
import { OWNER_WORDS_ENV, parseOwnerWords } from "../policy/explicit.ts";

const FS_HOOK = Symbol.for("cypher.permissions.fs");
const APPLY_PATCH = "apply_patch";
export const OWN_TOOLS = new Set(["read", "write", "edit", "ls", "grep", "find", "bash", "request_permission"]);

type AnyResult = { content: { type: string; text?: string }[]; details?: unknown; isError?: boolean; structuredContent?: unknown };

export default function cypherPermissions(pi: ExtensionAPI): void {
  if (!permissionControlEnabled(getAgentDir())) return;

  let permissions: Permissions | undefined;

  const state = (ctx: { cwd: string; sessionManager?: ExtensionContext["sessionManager"] }): Permissions => {
    if (!permissions) {
      permissions = new Permissions({
        agentDir: getAgentDir(),
        chatId: process.env.CYPHER_CHAT_ID || undefined,
        cwd: ctx.cwd,
        levelEnv: process.env.CYPHER_PERMISSION_LEVEL,
        // What the owner wrote, as the engine knows it (agent-written briefs and steering left out).
        ownerWords: parseOwnerWords(process.env[OWNER_WORDS_ENV]),
      });
      permissions.useHost(piChatHost(ctx));
      permissions.reload(ctx.cwd, ctx.sessionManager?.getBranch() ?? []);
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
    const chatId = process.env.CYPHER_CHAT_ID;
    const module = process.env.CYPHER_ENGINE_CLIENT_MODULE;
    if (!chatId || !module) return undefined;
    let client: { call(method: string, params?: unknown, options?: { timeoutMs?: number }): Promise<{ words?: unknown } | undefined>; close(): void } | undefined;
    try {
      const { connectEngine } = await import(pathToFileURL(module).href);
      client = await connectEngine({ timeoutMs: 2000 });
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
    const chatId = process.env.CYPHER_CHAT_ID;
    const module = process.env.CYPHER_ENGINE_CLIENT_MODULE;
    if (!chatId || !module) return undefined;
    let client: { call(method: string, params?: unknown, options?: { timeoutMs?: number }): Promise<{ level?: unknown } | undefined>; close(): void } | undefined;
    try {
      const { connectEngine } = await import(pathToFileURL(module).href);
      client = await connectEngine({ timeoutMs: 2000 });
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
    ui: ctx.ui,
    signal: signal ?? ctx.signal,
    branch: () => ctx.sessionManager.getBranch(),
    abort: () => ctx.abort(),
    complete: async (system, prompt, completionSignal) => {
      const configured = permissions?.config.judge.model;
      let model = ctx.model;
      if (configured) {
        const slash = configured.indexOf("/");
        if (slash > 0) model = ctx.modelRegistry.find(configured.slice(0, slash), configured.slice(slash + 1)) ?? model;
      }
      if (!model) return undefined;
      const stream = ctx.modelRegistry.stream(
        model,
        { systemPrompt: system, messages: [{ role: "user", content: prompt, timestamp: Date.now() }] },
        // A one-off call: claude-bridge serves it in a separate Claude Code
        // process with this system prompt, instead of refusing a prompt the
        // chat's session never recorded.
        { signal: completionSignal, cacheRetention: "none" },
      );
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

  const fail = (message: string): never => {
    throw new Error(message);
  };

  /** A result that carries how permission control treated the call (its row in Cypher). */
  const withRecord = (result: AnyResult, record: PermissionRecord | undefined): AnyResult =>
    record ? { ...result, details: { ...(result.details as object | undefined), cypherPermissions: record } } : result;

  /** A call permission control refused: it did not run. */
  const refused = (reason: string, record: Omit<PermissionRecord, "outcome"> = {}): AnyResult => ({
    content: [{ type: "text", text: reason }],
    details: { cypherPermissions: { outcome: "denied", ...record } },
    isError: true,
  });

  /** Authorize, then run the real tool with checked operations. */
  const guarded = async <T>(
    ctx: ExtensionContext,
    signal: AbortSignal | undefined,
    tool: string,
    toolCallId: string,
    requests: AccessRequest[],
    run: (approved: Approved | undefined) => Promise<T>,
  ): Promise<T> => {
    const st = state(ctx);
    await st.syncLevel();
    if (!st.enforcing) {
      if (st.floorOnly) {
        const held = await st.fullAccessFiles(requests, { tool, toolCallId }, requestContext(ctx, signal, toolCallId));
        if (!held.ok) return refused(held.reason) as T;
      }
      return run(undefined);
    }
    const auth = await st.authorize(requests, { tool, toolCallId }, requestContext(ctx, signal, toolCallId));
    if (!auth.ok) return refused(auth.reason) as T;
    try {
      return withRecord((await run(auth.approved)) as AnyResult, auth.record) as T;
    } catch (error) {
      if (error instanceof PermissionDenied) return fail(error.message);
      throw error;
    }
  };

  // --- File tools --------------------------------------------------------------

  const baseRead = createReadToolDefinition(process.cwd());
  pi.registerTool({
    ...baseRead,
    async execute(id, params, signal, onUpdate, ctx) {
      return guarded(ctx, signal, "read", id, [{ capability: "read", path: params.path }], (approved) => {
        const st = state(ctx);
        const tool = approved
          ? createReadToolDefinition(ctx.cwd, {
              operations: {
                readFile: (path) => checkedReadFile(st, path, approved),
                access: (path) => checkedAccess(st, "read", path, constants.F_OK, approved),
                detectImageMimeType: (path) => checkedImageType(st, path, approved),
              },
            })
          : createReadToolDefinition(ctx.cwd);
        return tool.execute(id, params, signal, onUpdate, ctx);
      });
    },
  });

  const baseWrite = createWriteToolDefinition(process.cwd());
  pi.registerTool({
    ...baseWrite,
    async execute(id, params, signal, onUpdate, ctx) {
      const diff = typeof params.content === "string" ? `+++ ${params.path} (whole file)\n${params.content.slice(0, 4000)}` : undefined;
      return guarded(ctx, signal, "write", id, [{ capability: "write", path: params.path, diff }], (approved) => {
        const st = state(ctx);
        const tool = approved
          ? createWriteToolDefinition(ctx.cwd, {
              operations: {
                writeFile: (path, content) => checkedWriteFile(st, path, content, approved),
                mkdir: (dir) => checkedMkdir(st, dir, approved),
              },
            })
          : createWriteToolDefinition(ctx.cwd);
        return tool.execute(id, params, signal, onUpdate, ctx);
      });
    },
  });

  const baseEdit = createEditToolDefinition(process.cwd());
  pi.registerTool({
    ...baseEdit,
    async execute(id, params, signal, onUpdate, ctx) {
      const edits = Array.isArray((params as { edits?: unknown }).edits) ? (params as { edits: { oldText: string; newText: string }[] }).edits : [];
      const diff = edits
        .map((edit) => `${edit.oldText.split("\n").map((line) => `- ${line}`).join("\n")}\n${edit.newText.split("\n").map((line) => `+ ${line}`).join("\n")}`)
        .join("\n…\n");
      return guarded(ctx, signal, "edit", id, [{ capability: "write", path: params.path, diff }], (approved) => {
        const st = state(ctx);
        const tool = approved
          ? createEditToolDefinition(ctx.cwd, {
              operations: {
                readFile: (path) => checkedReadFile(st, path, approved),
                writeFile: (path, content) => checkedWriteFile(st, path, content, approved),
                access: (path) => checkedAccess(st, "write", path, constants.R_OK | constants.W_OK, approved),
              },
            })
          : createEditToolDefinition(ctx.cwd);
        return tool.execute(id, params, signal, onUpdate, ctx);
      });
    },
  });

  const baseLs = createLsToolDefinition(process.cwd());
  pi.registerTool({
    ...baseLs,
    async execute(id, params, signal, onUpdate, ctx) {
      const path = (params as { path?: string }).path || ".";
      return guarded(ctx, signal, "ls", id, [{ capability: "read", path }], (approved) => {
        const st = state(ctx);
        const tool = approved
          ? createLsToolDefinition(ctx.cwd, {
              operations: {
                exists: (target) => existsSync(target),
                stat: (target) => nodeFs.stat(target),
                readdir: (target) => checkedReaddir(st, target, approved),
              },
            })
          : createLsToolDefinition(ctx.cwd);
        return tool.execute(id, params, signal, onUpdate, ctx);
      });
    },
  });

  const baseFind = createFindToolDefinition(process.cwd());
  pi.registerTool({
    ...baseFind,
    async execute(id, params, signal, onUpdate, ctx) {
      // File names are not secrets: the search root is checked, fd runs as is.
      const path = (params as { path?: string }).path || ".";
      return guarded(ctx, signal, "find", id, [{ capability: "read", path }], () =>
        createFindToolDefinition(ctx.cwd).execute(id, params, signal, onUpdate, ctx),
      );
    },
  });

  const baseGrep = createGrepToolDefinition(process.cwd());
  pi.registerTool({
    ...baseGrep,
    async execute(id, params, signal, onUpdate, ctx) {
      const searchPath = (params as { path?: string }).path || ".";
      return guarded(ctx, signal, "grep", id, [{ capability: "read", path: searchPath }], async (approved) => {
        const st = state(ctx);
        if (!approved) return createGrepToolDefinition(ctx.cwd).execute(id, params, signal, onUpdate, ctx);
        const compiled = await st.compile({ readOnly: true, signal });
        const root = st.paths.canonical(searchPath, ctx.cwd);
        // Keep ripgrep away from denied files (it would exit 2 on the first
        // one); Landstrip enforces the same list underneath.
        const exclusions = compiled.policy.filesystem.denyRead
          .filter((path) => isUnder(path, root) && path !== root)
          .flatMap((path) => {
            const rel = relative(root, path).replace(/([[\]*?{}!\\])/g, "\\$1");
            return ["--glob", `!/${rel}`, "--glob", `!/${rel}/**`];
          });
        const policy = writePolicyFile(compiled.policy);
        const binary = st.status.binary!;
        try {
          const tool = createGrepToolDefinition(ctx.cwd, {
            operations: {
              isDirectory: async (target: string) => (await nodeFs.stat(target)).isDirectory(),
              readFile: async (target: string) => (await checkedReadFile(st, target, approved)).toString("utf8"),
            },
            spawnHook: ({ command, args }: { command: string; args: string[] }) => ({
              command: binary,
              args: ["run", "-p", policy.path, "--", command, ...exclusions, ...args],
            }),
          } as Parameters<typeof createGrepToolDefinition>[1]);
          const result = (await tool.execute(id, params, signal, onUpdate, ctx)) as AnyResult;
          return dropSensitiveLines(result, st, root, approved) as never;
        } finally {
          policy.dispose();
        }
      });
    },
  });

  /** Defense in depth: drop result lines from files the agent may not read. */
  function dropSensitiveLines(result: AnyResult, st: Permissions, root: string, approved: Approved): AnyResult {
    const isFile = !isDirectory(root);
    const cache = new Map<string, boolean>();
    const allowed = (rel: string) => {
      if (cache.has(rel)) return cache.get(rel)!;
      const target = isFile ? root : st.paths.canonical(rel, root);
      let ok = true;
      try {
        st.assert("read", target, approved);
      } catch {
        ok = false;
      }
      cache.set(rel, ok);
      return ok;
    };
    let dropped = 0;
    const content = result.content.map((part) => {
      if (part.type !== "text" || typeof part.text !== "string") return part;
      const lines = part.text.split("\n").filter((line) => {
        const match = line.match(/^(.+?)[:-](\d+)[:-] /);
        if (!match) return true;
        if (allowed(match[1])) return true;
        dropped++;
        return false;
      });
      if (dropped) lines.push(`[permissions] ${dropped} result line(s) from files the agent may not read were omitted.`);
      return { ...part, text: lines.join("\n") };
    });
    return { ...result, content };
  }

  // --- Bash ---------------------------------------------------------------------

  const baseBash = createBashToolDefinition(process.cwd());
  pi.registerTool({
    ...baseBash,
    parameters: Type.Object({
      ...(baseBash.parameters as unknown as { properties: Record<string, never> }).properties,
      escalate: Type.Optional(
        Type.Object(
          {
            label: Type.String({ description: "What the command is for, in plain words the user understands, e.g. \"Deploy to the server web\"" }),
            reason: Type.String({ description: "Why it needs what the sandbox withholds" }),
            patterns: Type.Optional(
              Type.Array(Type.Array(Type.String()), {
                description:
                  "Optional patterns for later commands like this one, which the user can allow for the chat or always: each the program then its words; `*` matches within a word, `**` any number of words. Commands you give none get Cypher's own: the program and its subcommand (`git push …`, `xcrun simctl …`), the host for ssh, a script by its path, or the command as written for programs like rm, cp, curl and cat. Propose one only to cover a different scope, e.g. [\"ssh\", \"deploy@web\", \"**\"].",
              }),
            ),
          },
          {
            description:
              "Ask to run this command outside the sandbox, as the user: with their files, credentials, keys, keychain, network and processes. A reviewing model approves it when it plainly serves the user's request; otherwise the user is asked. Use it only when the command needs something the sandbox withholds.",
          },
        ),
      ),
    }) as unknown as typeof baseBash.parameters,
    promptGuidelines: [
      ...(baseBash.promptGuidelines ?? []),
      "bash runs in a sandbox: the project folders, temp directories, toolchain caches and (in a git worktree) the repository's objects and refs are writable; the rest of the machine is readable except sensitive files (.env, keys, ~/.ssh keys, credentials); the network is open. Commands that need more (credentials for ssh, git push, gh or cloud CLIs; other processes; the keychain; launchctl; simulators; Docker's socket) fail in it.",
      "Commands that only inspect what the sandbox cannot reach (lsof, gh run/pr view and list, git fetch, docker ps and logs, kubectl get, cloud describe and list, launchctl list) run outside it on their own, without escalate. So does stopping a process this chat started, by its pid; stopping one that runs in the project folders (a dev instance or test server it started) goes to the reviewing model.",
      "Try a command in the sandbox first unless it obviously needs credentials, other processes or system services. When it needs more, run it again with `escalate` (label and reason). The reviewing model approves what plainly serves the user's request (checking the work counts: builds, tests, the chat's dev instance, screenshots) and remembers it for the chat, or approves it once; otherwise the user decides, and can keep it for the project. Dangerous commands (publishing, deploying, pushing to the default branch or tags, deleting outside the project folders, stopping processes this chat did not start, installing system-wide, reading secrets, touching the installed Cypher app or its data in ~/.cypher) always ask the user; test with the chat's own dev instance instead. Make the label and reason say plainly how it serves what the user asked. Do not work around the sandbox in other ways.",
      "Commands that may leave the sandbox read best plainly: name programs directly, not through `bash -c`, `eval` or an interpreter, which no rule can allow. `NAME=value cmd`, `nohup`, `timeout`, `nice`, a trailing `&`, `( … & )`, `if`, `for`, `case`, `{ …; }`, `$HOME`, `$PWD`, variables set to a literal earlier in the line (`E=~/x; chmod 700 $E`) and a message written as `\"$(cat <<'EOF' … EOF)\"` are fine; a shell function is not. Write paths and pids literally (not `$(pwd)` or `$(pgrep …)`): a word known only when the line runs counts as the worst it could be.",
      "Escalate only the part that needs it: write its output to a file in the project folder or temp, or pipe it to plain filters (grep, sort, uniq, wc, cut, tr, head, tail, awk and sed programs that only print), and do other work in later commands in the sandbox. A line that also runs a script, an interpreter or other commands outside can only be approved once, so the user is asked again every time.",
    ],
    async execute(id, params, signal, onUpdate, ctx) {
      const st = state(ctx);
      const { shellPath, commandPrefix, shell } = shellSettings();
      const { escalate, ...bashParams } = params as typeof params & { escalate?: { label?: string; reason?: string; patterns?: string[][] } };
      // Every command carries the chat's marker, so its processes can be told from the user's (`ownsProcesses`).
      const marker = st.processMarker;
      const marked = (env: NodeJS.ProcessEnv) => (marker ? { ...env, [marker.name]: marker.value } : env);
      const outside = () =>
        createBashToolDefinition(ctx.cwd, { shellPath, commandPrefix, spawnHook: (context) => ({ ...context, env: marked(context.env) }) });
      await st.syncLevel();
      if (!st.enforcing) {
        if (st.floorOnly) {
          const held = await st.fullAccessCommand(String(params.command ?? ""), ctx.cwd, requestContext(ctx, signal, id));
          if (!held.ok) return refused(held.reason) as never;
        }
        return outside().execute(id, bashParams, signal, onUpdate, ctx);
      }
      const command = String(params.command ?? "");
      st.shellPrefix = Boolean(commandPrefix);
      st.setTurn(ctx.sessionManager.getBranch());
      const check = st.checkCommand(command, ctx.cwd, { escalated: escalate !== undefined });
      const purpose = escalate?.label?.trim() || undefined;
      if (check.kind === "deny") {
        st.audit.write({ tool: "bash", command, capability: "escalate", decision: "deny", decidedBy: "rule", reason: check.reason });
        return refused(check.reason, { purpose }) as never;
      }
      // Outside the sandbox: commands the user allowed, or this one if the
      // user approves the agent's request now.
      let ranOutside: { note: string; record: PermissionRecord } | undefined;
      // Every path consults the owner's denials and the floor (round 6, W1, core.ts `gate`): a rule-allowed line
      // that is held is reviewed as an escalation; a sandboxed one is refused with what holds it.
      const held = check.kind === "outside" ? await st.gateLine("bash:outside", command, ctx.cwd) : !escalate ? await st.gateLine("bash:sandbox", command, ctx.cwd) : undefined;
      if (held && check.kind !== "outside" && !escalate) {
        const reason = held.review
          ? `Permission denied: ${held.reason} (${held.detail}). Run it again with \`escalate\` to have it reviewed.`
          : `Permission denied: ${held.reason} (${held.detail}). Only the user can allow this: run it again with \`escalate\` to ask them.`;
        st.audit.write({ tool: "bash", command, capability: "escalate", decision: "deny", decidedBy: "policy", reason, prompted: false });
        return refused(reason, { purpose }) as never;
      }
      if (check.kind === "outside" && !held) {
        const rules = [...new Set(check.rules.map((rule) => describePattern(rule.match)))];
        st.audit.write({ tool: "bash", command, capability: "escalate", decision: "allow", decidedBy: rules.length ? "rule" : "inspect", tier: check.tier, prompted: false });
        const why = [...(check.inspected ? ["it only inspects"] : []), ...(rules.length ? [`allowed by ${rules.map((rule) => `\`${rule}\``).join(", ")}`] : [])];
        ranOutside = {
          note: why.join("; "),
          record: { outcome: "outside", scope: "rule", rule: rules.length ? rules.join(", ") : "inspection", purpose: check.rules.find((rule) => rule.label)?.label },
        };
      } else if (escalate || held) {
        const outcome = await st.requestEscalation(command, escalate ?? { label: purpose ?? "a command your rules allow", reason: `${held!.reason}: ${held!.detail}` }, requestContext(ctx, signal, id));
        if (!outcome.ok) return refused(outcome.reason, { purpose }) as never;
        const by = outcome.by === "judge" ? " by the reviewing model" : "";
        ranOutside = {
          note:
            outcome.scope === "once"
              ? `approved once${by}${outcome.by === "judge" ? " (it remembers this kind of command for the chat)" : ""}${outcome.onceOnly ? `; no rule could cover it, because ${outcome.onceOnly}. Next time, escalate only the command that needs it and do the rest in the sandbox` : ""}`
              : outcome.scope === "rule"
                ? "allowed by an approval given meanwhile"
                : outcome.scope === "task"
                  ? "approved for this task: commands like it with the same danger run until the user's next message"
                  : outcome.scope === "project"
                    ? `approved always in ${st.projectName}`
                    : `approved ${outcome.scope === "chat" ? "for this chat" : "always"}`,
          record: { outcome: "outside", scope: outcome.scope === "project" ? "always" : outcome.scope === "task" ? "once" : outcome.scope, purpose },
        };
      }
      // What it makes is this task's own from now on (created.ts): planned before it runs, settled on its result.
      const creations = st.planCreated(command, ctx.cwd);
      if (ranOutside) {
        const note = `[permissions] Ran outside the sandbox (${ranOutside.note}).`;
        try {
          const result = (await outside().execute(id, bashParams, signal, onUpdate, ctx)) as AnyResult;
          st.settleCreated(creations, bashOutcome(result));
          return withRecord({ ...result, content: [...result.content, { type: "text", text: note }] }, ranOutside.record) as never;
        } catch (error) {
          st.settleCreated(creations, {});
          if (error instanceof Error) error.message = `${error.message}\n\n${note}`;
          throw error;
        }
      }
      // Filtered network: the command reaches the network only through the
      // proxy, which asks about new domains in this call's context.
      const proxyPort = await st.proxyPort();
      const compiled = await st.compile({ signal, proxyPort });
      const viaProxy = compiled.policy.network.httpProxyPort;
      const policy = writePolicyFile(compiled.policy);
      const binary = st.status.binary!;
      st.beginCommand(id, command, requestContext(ctx, signal, id));
      const tool = createBashToolDefinition(ctx.cwd, {
        shellPath,
        commandPrefix,
        spawnHook: (context) => ({
          command: wrapCommand(binary, policy.path, shell, context.command),
          cwd: context.cwd,
          env: marked({ ...scrubEnv(context.env, st.config.envScrub), ...(viaProxy !== undefined ? st.proxyEnv(viaProxy) : {}) }),
        }),
      });
      const forward = onUpdate
        ? (update: Parameters<NonNullable<typeof onUpdate>>[0]) =>
            onUpdate({
              ...update,
              content: update.content.map((part) => (part.type === "text" ? { ...part, text: parseDenials(part.text).rest } : part)),
            })
        : undefined;
      try {
        const result = (await tool.execute(id, bashParams, signal, forward, ctx)) as AnyResult;
        st.settleCreated(creations, bashOutcome(result));
        return annotateBash(result, st, compiled) as never;
      } catch (error) {
        st.settleCreated(creations, {});
        if (error instanceof Error) {
          const { denials, rest } = parseDenials(error.message);
          error.message = denials.length || DENIAL_TEXT.test(rest) ? `${rest}\n\n${st.denialHint(compiled, denials)}` : rest;
        }
        throw error;
      } finally {
        st.endCommand(id);
        policy.dispose();
      }
    },
  });

  /** A bash call's exit status and its whole output, as the tool reports them (structuredContent). */
  function bashOutcome(result: AnyResult): { exitCode?: number; output?: string } {
    const structured = result.structuredContent as { output?: unknown; exit_code?: unknown; truncated?: unknown } | undefined;
    const exitCode = typeof structured?.exit_code === "number" ? structured.exit_code : undefined;
    // A truncated output's last line may not be the command's.
    const output = typeof structured?.output === "string" && structured.truncated !== true ? parseDenials(structured.output).rest : undefined;
    return { ...(exitCode !== undefined ? { exitCode } : {}), ...(output !== undefined ? { output } : {}) };
  }

  function annotateBash(result: AnyResult, st: Permissions, compiled: Awaited<ReturnType<Permissions["compile"]>>): AnyResult {
    const text = result.content.map((part) => (part.type === "text" ? (part.text ?? "") : "")).join("\n");
    const { denials, rest } = parseDenials(text);
    const structured = result.structuredContent as { output?: string } | undefined;
    const structuredContent = structured && typeof structured.output === "string" ? { ...structured, output: parseDenials(structured.output).rest } : result.structuredContent;
    const failed = result.isError === true;
    const denied = denials.length > 0 || (failed && DENIAL_TEXT.test(rest));
    if (!denied) {
      return denials.length || rest !== text ? { ...result, content: [{ type: "text", text: rest }], structuredContent } : result;
    }
    for (const denial of denials) {
      st.audit.write({ tool: "bash", capability: denial.kind === "network" ? "network" : denial.operation, paths: [denial.target], decision: "deny", decidedBy: "sandbox" });
    }
    return withRecord({ ...result, content: [{ type: "text", text: `${rest}\n\n${st.denialHint(compiled, denials)}` }], structuredContent }, { outcome: "blocked" });
  }

  // --- request_permission -----------------------------------------------------------

  pi.registerTool({
    name: "request_permission",
    label: "Request permission",
    description:
      "Ask for file access the permission rules do not give the file tools (read, write, edit, ls, grep, find) by default: writing outside the project folders, writing protected files (.git/config, git hooks, shell startup files), or reading/writing sensitive files (.env, keys, credentials). Not for bash: a command that needs more runs again with `escalate`.",
    promptSnippet: "Request file access beyond the permission defaults (then retry the file tool)",
    promptGuidelines: [
      "File tools run under permission rules: the project folders are readable and writable; other paths are readable but not writable; sensitive files (.env, keys, credentials) are neither. Protected files such as .git/config and git hooks need approval to write.",
      "When a file tool fails with a permission denial, call request_permission with the paths, then retry the same call. Do not try to work around a denial.",
    ],
    parameters: Type.Object({
      capability: Type.Union([Type.Literal("read"), Type.Literal("write")], { description: "read, or write (write includes read)" }),
      paths: Type.Array(Type.String(), { description: "The files or directories the file tools need" }),
      reason: Type.String({ description: "Why this access serves the user's request" }),
    }),
    async execute(id, params, signal, _onUpdate, ctx) {
      const st = state(ctx);
      await st.syncLevel();
      const outcome = await st.requestPermission(params, requestContext(ctx, signal, id));
      if (!outcome.ok) return refused(outcome.text) as never;
      return withRecord({ content: [{ type: "text", text: outcome.text }], details: undefined }, outcome.record) as never;
    },
  });

  // --- apply_patch (pi-codex-tools) and other tools ----------------------------------

  const inflightKey = (id: string) => `call:${id}`;

  (globalThis as Record<symbol, unknown>)[FS_HOOK] = {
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
        for (const approved of st.inflight.values()) if (approved.coversParentOf(st.paths.canonical(path, process.cwd()))) covered = true;
        if (!covered) st.assert("write", path, undefined);
      }
      return nodeFs.mkdir(path, options as never);
    },
    unlink: async (path: string) => {
      const st = permissions;
      const canonical = st && st.enforcing ? st.assert("write", path, undefined) : path;
      return nodeFs.unlink(canonical);
    },
  };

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

function isDirectory(path: string): boolean {
  try {
    return statSync(path).isDirectory();
  } catch {
    return false;
  }
}
