/**
 * Cypher's file and shell tools and `request_permission`, defined once for
 * both runtimes (docs/design/runtimes.md §6.1). Each is Pi's own tool
 * (`createReadToolDefinition`, …, from `@earendil-works/pi-coding-agent`)
 * wrapped with the permission library's checked filesystem operations, and
 * `bash` (and the ripgrep behind `grep`) run inside Landstrip with a policy
 * compiled per launch — so the schemas the model sees and the enforcement are
 * the same wherever the tool is registered.
 *
 * The handlers reach the chat only through `CheckedChat`, which each adapter
 * builds (the Pi extension: extensions/cypher-permissions.ts). On the Claude
 * runtime, `read` and `find` are not offered: Claude Code's `Read` and `Glob`
 * serve them (D3), and the policy's PreToolUse hook decides those.
 */
import { constants, existsSync, statSync } from "node:fs";
import * as nodeFs from "node:fs/promises";
import { relative } from "node:path";
import {
  createBashToolDefinition,
  createEditToolDefinition,
  createFindToolDefinition,
  createGrepToolDefinition,
  createLsToolDefinition,
  createReadToolDefinition,
  createWriteToolDefinition,
} from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";
import {
  Approved,
  checkedAccess,
  checkedImageType,
  checkedMkdir,
  checkedReaddir,
  checkedReadFile,
  checkedWriteFile,
  PermissionDenied,
  Permissions,
} from "../policy/core.ts";
import type { AccessRequest, PermissionRecord } from "../policy/core.ts";
import type { RequestHost } from "../policy/host.ts";
import { DENIAL_TEXT, parseDenials, scrubEnv, wrapCommand, writePolicyFile } from "../policy/sandbox.ts";
import { isUnder } from "../policy/paths.ts";
import { describePattern } from "../policy/commands.ts";
import { fromPiDefinition } from "./tool.ts";
import type { CypherTool, ToolResult } from "./tool.ts";

/** The names these tools register under (the permission extension decides every other tool in `tool_call`). */
export const OWN_TOOLS = new Set(["read", "write", "edit", "ls", "grep", "find", "bash", "request_permission"]);

/** What a checked tool needs from the chat it runs in; each runtime's adapter builds it per call. */
export interface CheckedChat {
  cwd: string;
  /** The chat's permission state (one per chat process). */
  permissions(): Permissions;
  /** One call's host (policy/host.ts), after the turn is brought up to date. */
  request(signal: AbortSignal | undefined, toolUseId: string): RequestHost;
  /** The conversation so far (the turn a task grant lasts for). */
  branch(): readonly unknown[];
  /** The owner's shell settings (Pi's `shellPath`, `shellCommandPrefix`) and the shell to wrap. */
  shell(): { shellPath?: string; commandPrefix?: string; shell: string };
  /** What Pi's tool factories' `execute` takes as its last argument (Pi's `ExtensionContext` on Pi). */
  factoryContext: unknown;
  /**
   * The shell backend for one `bash` call (Pi's `BashOperations`); undefined: Pi's own local one.
   * The Claude driver runs each command in a recorded process group (docs/design/runtimes.md §6.3).
   */
  bashOperations?(toolUseId: string): unknown;
}

type AnyResult = ToolResult;
type Tool = CypherTool<any, CheckedChat>;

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
async function guarded<T>(
  chat: CheckedChat,
  signal: AbortSignal | undefined,
  tool: string,
  toolCallId: string,
  requests: AccessRequest[],
  run: (approved: Approved | undefined) => Promise<T>,
): Promise<T> {
  const st = chat.permissions();
  await st.syncLevel();
  if (!st.enforcing) {
    if (st.floorOnly) {
      const held = await st.fullAccessFiles(requests, { tool, toolCallId }, chat.request(signal, toolCallId));
      if (!held.ok) return refused(held.reason) as T;
    }
    return run(undefined);
  }
  const auth = await st.authorize(requests, { tool, toolCallId }, chat.request(signal, toolCallId));
  if (!auth.ok) return refused(auth.reason) as T;
  try {
    return withRecord((await run(auth.approved)) as AnyResult, auth.record) as T;
  } catch (error) {
    if (error instanceof PermissionDenied) return fail(error.message);
    throw error;
  }
}

/** Pi's factory tools take `(id, params, signal, onUpdate, ctx)`. */
type Executable = { execute(id: string, params: any, signal: AbortSignal | undefined, onUpdate: any, ctx: any): Promise<unknown> };
const run = (tool: Executable, id: string, params: unknown, signal: AbortSignal | undefined, onUpdate: unknown, chat: CheckedChat) =>
  tool.execute(id, params, signal, onUpdate, chat.factoryContext) as Promise<AnyResult>;

/**
 * The checked tools, in the order Pi registers them. Built from Pi's
 * factories for `process.cwd()` (their descriptions and schemas do not depend
 * on it); each call builds the real tool for the chat's cwd.
 */
export function checkedTools(): Tool[] {
  return [readTool(), writeTool(), editTool(), lsTool(), findTool(), grepTool(), bashTool(), requestPermissionTool()];
}

/** The tool a file-tool denial points the agent to; only permission control denies, so only it offers the tool. */
export const PERMISSION_TOOL = "request_permission";

/**
 * The checked tools a chat is offered, one rule for every runtime (permission-runtime-gaps item 6): with permission
 * control off nothing denies a file tool, so `request_permission` is not offered. Pi registers none of these then
 * (extensions/cypher-permissions.ts: the extension returns before registering, and its own tools run); the Claude
 * and Antigravity drivers run Cypher's checked tools either way (unchecked when off), less this one. `names`: the
 * runtime's subset (Antigravity's `AGY_CHECKED_TOOLS`), in table order.
 */
export function offeredCheckedTools(controlEnabled: boolean, names?: readonly string[]): Tool[] {
  return checkedTools().filter((tool) => (names === undefined || names.includes(tool.name)) && (controlEnabled || tool.name !== PERMISSION_TOOL));
}

// --- File tools --------------------------------------------------------------

function readTool(): Tool {
  return fromPiDefinition(createReadToolDefinition(process.cwd()), {
    readOnly: true,
    // Claude Code's `Read` serves it there (D3).
    runtimes: ["pi"],
    async handler(params, { signal, progress, toolUseId: id, chat }) {
      return guarded(chat, signal, "read", id, [{ capability: "read", path: params.path }], (approved) => {
        const st = chat.permissions();
        const tool = approved
          ? createReadToolDefinition(chat.cwd, {
              operations: {
                readFile: (path) => checkedReadFile(st, path, approved),
                access: (path) => checkedAccess(st, "read", path, constants.F_OK, approved),
                detectImageMimeType: (path) => checkedImageType(st, path, approved),
              },
            })
          : createReadToolDefinition(chat.cwd);
        return run(tool, id, params, signal, progress, chat);
      });
    },
  });
}

function writeTool(): Tool {
  return fromPiDefinition(createWriteToolDefinition(process.cwd()), {
    async handler(params, { signal, progress, toolUseId: id, chat }) {
      const diff = typeof params.content === "string" ? `+++ ${params.path} (whole file)\n${params.content.slice(0, 4000)}` : undefined;
      return guarded(chat, signal, "write", id, [{ capability: "write", path: params.path, diff }], (approved) => {
        const st = chat.permissions();
        const tool = approved
          ? createWriteToolDefinition(chat.cwd, {
              operations: {
                writeFile: (path, content) => checkedWriteFile(st, path, content, approved),
                mkdir: (dir) => checkedMkdir(st, dir, approved),
              },
            })
          : createWriteToolDefinition(chat.cwd);
        return run(tool, id, params, signal, progress, chat);
      });
    },
  });
}

function editTool(): Tool {
  return fromPiDefinition(createEditToolDefinition(process.cwd()), {
    async handler(params, { signal, progress, toolUseId: id, chat }) {
      const edits = Array.isArray((params as { edits?: unknown }).edits) ? (params as { edits: { oldText: string; newText: string }[] }).edits : [];
      const diff = edits
        .map((edit) => `${edit.oldText.split("\n").map((line) => `- ${line}`).join("\n")}\n${edit.newText.split("\n").map((line) => `+ ${line}`).join("\n")}`)
        .join("\n…\n");
      return guarded(chat, signal, "edit", id, [{ capability: "write", path: params.path, diff }], (approved) => {
        const st = chat.permissions();
        const tool = approved
          ? createEditToolDefinition(chat.cwd, {
              operations: {
                readFile: (path) => checkedReadFile(st, path, approved),
                writeFile: (path, content) => checkedWriteFile(st, path, content, approved),
                access: (path) => checkedAccess(st, "write", path, constants.R_OK | constants.W_OK, approved),
              },
            })
          : createEditToolDefinition(chat.cwd);
        return run(tool, id, params, signal, progress, chat);
      });
    },
  });
}

function lsTool(): Tool {
  return fromPiDefinition(createLsToolDefinition(process.cwd()), {
    readOnly: true,
    async handler(params, { signal, progress, toolUseId: id, chat }) {
      const path = (params as { path?: string }).path || ".";
      return guarded(chat, signal, "ls", id, [{ capability: "read", path }], (approved) => {
        const st = chat.permissions();
        const tool = approved
          ? createLsToolDefinition(chat.cwd, {
              operations: {
                exists: (target) => existsSync(target),
                stat: (target) => nodeFs.stat(target),
                readdir: (target) => checkedReaddir(st, target, approved),
              },
            })
          : createLsToolDefinition(chat.cwd);
        return run(tool, id, params, signal, progress, chat);
      });
    },
  });
}

function findTool(): Tool {
  return fromPiDefinition(createFindToolDefinition(process.cwd()), {
    readOnly: true,
    // Claude Code's `Glob` serves it there (D3).
    runtimes: ["pi"],
    async handler(params, { signal, progress, toolUseId: id, chat }) {
      // File names are not secrets: the search root is checked, fd runs as is.
      const path = (params as { path?: string }).path || ".";
      return guarded(chat, signal, "find", id, [{ capability: "read", path }], () => run(createFindToolDefinition(chat.cwd), id, params, signal, progress, chat));
    },
  });
}

function grepTool(): Tool {
  return fromPiDefinition(createGrepToolDefinition(process.cwd()), {
    readOnly: true,
    async handler(params, { signal, progress, toolUseId: id, chat }) {
      const searchPath = (params as { path?: string }).path || ".";
      return guarded(chat, signal, "grep", id, [{ capability: "read", path: searchPath }], async (approved) => {
        const st = chat.permissions();
        if (!approved) return run(createGrepToolDefinition(chat.cwd), id, params, signal, progress, chat);
        const compiled = await st.compile({ readOnly: true, signal });
        const root = st.paths.canonical(searchPath, chat.cwd);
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
          const tool = createGrepToolDefinition(chat.cwd, {
            operations: {
              isDirectory: async (target: string) => (await nodeFs.stat(target)).isDirectory(),
              readFile: async (target: string) => (await checkedReadFile(st, target, approved)).toString("utf8"),
            },
            spawnHook: ({ command, args }: { command: string; args: string[] }) => ({
              command: binary,
              args: ["run", "-p", policy.path, "--", command, ...exclusions, ...args],
            }),
          } as Parameters<typeof createGrepToolDefinition>[1]);
          const result = await run(tool, id, params, signal, progress, chat);
          return dropSensitiveLines(result, st, root, approved);
        } finally {
          policy.dispose();
        }
      });
    },
  });
}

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

function bashTool(): Tool {
  const baseBash = createBashToolDefinition(process.cwd());
  return fromPiDefinition(baseBash, {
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
    }),
    promptGuidelines: [
      ...(baseBash.promptGuidelines ?? []),
      "bash runs in a sandbox: the project folders, temp directories, toolchain caches and (in a git worktree) the repository's objects and refs are writable; the rest of the machine is readable except sensitive files (.env, keys, ~/.ssh keys, credentials); the network is open. Commands that need more (credentials for ssh, git push, gh or cloud CLIs; other processes; the keychain; launchctl; simulators; Docker's socket) fail in it.",
      "Commands that only inspect what the sandbox cannot reach (lsof, gh run/pr view and list, git fetch, docker ps and logs, kubectl get, cloud describe and list, launchctl list) run outside it on their own, without escalate. So does stopping a process this chat started, by its pid; stopping one that runs in the project folders (a dev instance or test server it started) goes to the reviewing model.",
      "Try a command in the sandbox first unless it obviously needs credentials, other processes or system services. When it needs more, run it again with `escalate` (label and reason). The reviewing model approves what plainly serves the user's request (checking the work counts: builds, tests, the chat's dev instance, screenshots) and remembers it for the chat, or approves it once; otherwise the user decides, and can keep it for the project. Dangerous commands (publishing, deploying, pushing to the default branch or tags, deleting outside the project folders, stopping processes this chat did not start, installing system-wide, reading secrets, touching the installed Cypher app or its data in ~/.cypher) go to the reviewing model too, which approves one only when the user clearly asked for it in recent turns; otherwise the user is asked. A secret leaving this machine or a change to the permission system always asks the user. Test with the chat's own dev instance instead. Make the label and reason say plainly how it serves what the user asked. Do not work around the sandbox in other ways.",
      "Commands that may leave the sandbox read best plainly: name programs directly, not through `bash -c`, `eval` or an interpreter, which no rule can allow. `NAME=value cmd`, `nohup`, `timeout`, `nice`, a trailing `&`, `( … & )`, `if`, `for`, `case`, `{ …; }`, `$HOME`, `$PWD`, variables set to a literal earlier in the line (`E=~/x; chmod 700 $E`) and a message written as `\"$(cat <<'EOF' … EOF)\"` are fine; a shell function is not. Write paths and pids literally (not `$(pwd)` or `$(pgrep …)`): a word known only when the line runs counts as the worst it could be.",
      "Escalate only the part that needs it: write its output to a file in the project folder or temp, or pipe it to plain filters (grep, sort, uniq, wc, cut, tr, head, tail, awk and sed programs that only print), and do other work in later commands in the sandbox. A line that also runs a script, an interpreter or other commands outside can only be approved once, so the user is asked again every time.",
    ],
    handler: runBash,
  });
}

async function runBash(params: any, { signal, progress: onUpdate, toolUseId: id, chat }: Parameters<Tool["handler"]>[1]): Promise<AnyResult> {
  const st = chat.permissions();
  const { shellPath, commandPrefix, shell } = chat.shell();
  const { escalate, ...bashParams } = params as { command?: unknown; escalate?: { label?: string; reason?: string; patterns?: string[][] } };
  // Every command carries the chat's marker, so its processes can be told from the user's (`ownsProcesses`).
  const marker = st.processMarker;
  const marked = (env: NodeJS.ProcessEnv) => (marker ? { ...env, [marker.name]: marker.value } : env);
  const operations = chat.bashOperations?.(id) as never;
  const outside = () =>
    createBashToolDefinition(chat.cwd, { shellPath, commandPrefix, operations, spawnHook: (context) => ({ ...context, env: marked(context.env) }) });
  await st.syncLevel();
  if (!st.enforcing) {
    if (st.floorOnly) {
      const held = await st.fullAccessCommand(String(params.command ?? ""), chat.cwd, chat.request(signal, id));
      if (!held.ok) return refused(held.reason);
    }
    return run(outside(), id, bashParams, signal, onUpdate, chat);
  }
  const command = String(params.command ?? "");
  st.shellPrefix = Boolean(commandPrefix);
  const decided = await decideCommand(st, command, chat.cwd, escalate, chat.branch(), () => chat.request(signal, id));
  if (!decided.ok) return refused(decided.reason, { purpose: decided.purpose });
  const ranOutside = decided.outside;
  // What it makes is this task's own from now on (created.ts): planned before it runs, settled on its result.
  const creations = st.planCreated(command, chat.cwd);
  if (ranOutside) {
    const note = `[permissions] Ran outside the sandbox (${ranOutside.note}).`;
    try {
      const result = await run(outside(), id, bashParams, signal, onUpdate, chat);
      st.settleCreated(creations, bashOutcome(result));
      return withRecord({ ...result, content: [...result.content, { type: "text", text: note }] }, ranOutside.record);
    } catch (error) {
      st.settleCreated(creations, {});
      if (error instanceof Error) error.message = `${error.message}\n\n${note}`;
      throw error;
    }
  }
  return runSandboxed(st, chat, command, id, bashParams, signal, onUpdate, shellPath, commandPrefix, shell, operations, marked, creations);
}

/** What the policy decided for a command: refused (why), sandboxed, or outside the sandbox (why, the record). */
export type CommandDecision = { ok: false; reason: string; purpose?: string } | { ok: true; outside?: { note: string; record: PermissionRecord } };

/**
 * The bash tool's decision for one command, without running it: the deny rules, the owner's
 * denials and the floor, rule-allowed and inspecting lines, an escalation's review (the judge,
 * then the owner). Pi's and Claude's `bash` run it before their command; the Antigravity hook
 * runs it for agy's `run_command` (agy-driver/policy-host.ts), so the three ask the same thing.
 */
export async function decideCommand(
  st: ReturnType<CheckedChat["permissions"]>,
  command: string,
  cwd: string,
  escalate: { label?: string; reason?: string; patterns?: string[][] } | undefined,
  branch: unknown,
  request: () => RequestHost,
): Promise<CommandDecision> {
  st.setTurn(branch as never);
  const check = st.checkCommand(command, cwd, { escalated: escalate !== undefined });
  const purpose = escalate?.label?.trim() || undefined;
  if (check.kind === "deny") {
    st.audit.write({ tool: "bash", command, capability: "escalate", decision: "deny", decidedBy: "rule", reason: check.reason });
    return { ok: false, reason: check.reason, purpose };
  }
  // Outside the sandbox: commands the user allowed, or this one if the
  // user approves the agent's request now.
  let ranOutside: { note: string; record: PermissionRecord } | undefined;
  // Every path consults the owner's denials and the floor (round 6, W1, core.ts `gate`): a rule-allowed line
  // that is held is reviewed as an escalation; a sandboxed one is refused with what holds it.
  const held = check.kind === "outside" ? await st.gateLine("bash:outside", command, cwd) : !escalate ? await st.gateLine("bash:sandbox", command, cwd) : undefined;
  if (held && check.kind !== "outside" && !escalate) {
    const reason = held.review
      ? `Permission denied: ${held.reason} (${held.detail}). Run it again with \`escalate\` to have it reviewed.`
      : `Permission denied: ${held.reason} (${held.detail}). Only the user can allow this: run it again with \`escalate\` to ask them.`;
    st.audit.write({ tool: "bash", command, capability: "escalate", decision: "deny", decidedBy: "policy", reason, prompted: false });
    return { ok: false, reason, purpose };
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
    const outcome = await st.requestEscalation(command, escalate ?? { label: purpose ?? "a command your rules allow", reason: `${held!.reason}: ${held!.detail}` }, request());
    if (!outcome.ok) return { ok: false, reason: outcome.reason, purpose };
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
  return { ok: true, ...(ranOutside ? { outside: ranOutside } : {}) };
}

/** A command the policy left in the sandbox: run under Landstrip, the network through the proxy. */
async function runSandboxed(
  st: ReturnType<CheckedChat["permissions"]>,
  chat: CheckedChat,
  command: string,
  id: string,
  bashParams: Record<string, unknown>,
  signal: AbortSignal | undefined,
  onUpdate: any,
  shellPath: string | undefined,
  commandPrefix: string | undefined,
  shell: string | undefined,
  operations: never,
  marked: (env: NodeJS.ProcessEnv) => NodeJS.ProcessEnv,
  creations: ReturnType<ReturnType<CheckedChat["permissions"]>["planCreated"]>,
): Promise<AnyResult> {
  // Filtered network: the command reaches the network only through the
  // proxy, which asks about new domains in this call's context.
  const proxyPort = await st.proxyPort();
  const compiled = await st.compile({ signal, proxyPort });
  const viaProxy = compiled.policy.network.httpProxyPort;
  const policy = writePolicyFile(compiled.policy);
  const binary = st.status.binary!;
  st.beginCommand(id, command, chat.request(signal, id));
  const tool = createBashToolDefinition(chat.cwd, {
    shellPath,
    commandPrefix,
    operations,
    spawnHook: (context) => ({
      command: wrapCommand(binary, policy.path, shell, context.command),
      cwd: context.cwd,
      env: marked({ ...scrubEnv(context.env, st.config.envScrub), ...(viaProxy !== undefined ? st.proxyEnv(viaProxy) : {}) }),
    }),
  });
  const forward = onUpdate
    ? (update: AnyResult) =>
        onUpdate({
          ...update,
          content: update.content.map((part) => (part.type === "text" ? { ...part, text: parseDenials(part.text as string).rest } : part)),
        })
    : undefined;
  try {
    const result = await run(tool, id, bashParams, signal, forward, chat);
    st.settleCreated(creations, bashOutcome(result));
    return annotateBash(result, st, compiled);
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
}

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

function requestPermissionTool(): Tool {
  return {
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
    async handler(params, { signal, toolUseId: id, chat }) {
      const st = chat.permissions();
      await st.syncLevel();
      const outcome = await st.requestPermission(params, chat.request(signal, id));
      if (!outcome.ok) return refused(outcome.text);
      return withRecord({ content: [{ type: "text", text: outcome.text }], details: undefined }, outcome.record);
    },
  };
}

function isDirectory(path: string): boolean {
  try {
    return statSync(path).isDirectory();
  } catch {
    return false;
  }
}
