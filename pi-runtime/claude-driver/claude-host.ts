/**
 * The permission library's Claude host adapter (docs/design/runtimes.md §5.1, §5.2): the
 * library's `ChatHost` and `RequestHost` (policy/host.ts) built from the driver's session, and
 * the two SDK entry points that call it.
 *
 * - PreToolUse is the entry point for every call and always answers allow, deny or ask (a hook
 *   `allow` is final and `{}` would hand the call to CC's own rules, probe b):
 *   - Cypher's own tools (`mcp__cypher__*`) are allowed here: their handlers decide at execution
 *     through the same library calls the Pi adapter makes (tools/checked-tools.ts), so a
 *     decision and its owner question are the Pi tool's, word for word;
 *   - CC's `Read` and `Glob` are decided as Pi's `read` and `find` (`authorize`, D3);
 *   - `Artifact` (publish and delete) always asks the owner (D4, amended 2026-11-26); from CLI 2.1.341
 *     it is the `claude-artifacts` server, decided by its table (policy/claude-artifacts.ts): a
 *     publish, a delete or a read of another person's page asks every call, the rest as any MCP tool;
 *   - every other tool (WebSearch, WebFetch, the owner's MCP servers) as Pi's `tool_call` gate.
 *   When the decision needs the owner (the library opens a dialog) the hook answers `ask` at
 *   once and the decision keeps running; canUseTool, which CC calls next, waits for it.
 * - canUseTool answers from the record PreToolUse left for its tool_use_id; with none, denies.
 * - Every owner dialog leaves as a `policyAsk` (the `ask` callback) and comes back as `answer`.
 */
import { appendFileSync, existsSync, mkdirSync, readFileSync, rmSync } from "node:fs";
import { dirname } from "node:path";
import { pathToFileURL } from "node:url";

import { artifactTool, asksEveryCall, ARTIFACTS_PREFIX, ASK_REASONS } from "../policy/claude-artifacts.ts";
import type { ArtifactTool } from "../policy/claude-artifacts.ts";
import { Permissions, toolOverride } from "../policy/core.ts";
import type { PermissionRecord } from "../policy/core.ts";
import type { FloorHit } from "../policy/floor.ts";
import type { PermissionCard } from "../policy/card.ts";
import type { ChatHost, HostEntry, RequestHost } from "../policy/host.ts";
import { parseOwnerWords } from "../policy/explicit.ts";
import { piRipgrepFetch } from "../policy/discover.ts";
import type { DialogUi } from "../tools/ask-user.ts";
import { CYPHER_PREFIX } from "./tool-kinds.ts";
import type { ToolPermission } from "./mapper.ts";

const PROMPT_MARK = "cypher-permission: ";

/**
 * One owner question (proto UserInputQuestion, serde form). `permission` is the mark line's JSON as the policy
 * wrote it (core.ts `promptLine`): its kind, the call it gates and the permission card (proto `PermissionPrompt.card`,
 * docs/design/permission-card.md §2), carried whole.
 */
export type Question = { id: string; header: string; question: string; options: string[]; multiSelect: boolean; permission?: { kind: string; toolCallId?: string; card?: PermissionCard } };

/** Ask the owner (a `policyAsk` frame): the chosen labels, or undefined when cancelled/withdrawn. */
export type Ask = (question: Question, toolUseId: string | null, signal: AbortSignal | undefined) => Promise<string[] | undefined>;

/** A dialog title without its machine-readable last line, and what that line says (wire.rs `permission_prompt`). */
export function permissionPrompt(title: string): { text: string; permission?: Question["permission"] } {
  const lines = title.split("\n");
  let permission: Question["permission"];
  const kept = lines.filter((line) => {
    if (!line.startsWith(PROMPT_MARK)) return true;
    try {
      permission = JSON.parse(line.slice(PROMPT_MARK.length));
    } catch {
      permission = undefined;
    }
    return false;
  });
  if (kept.length === lines.length) return { text: title };
  return { text: kept.join("\n").trimEnd(), ...(permission ? { permission } : {}) };
}

type Decision = { ok: true; permission?: ToolPermission; updatedInput?: Record<string, unknown> } | { ok: false; reason: string; permission?: ToolPermission; abort?: boolean };
type HookOutput = { hookSpecificOutput: { hookEventName: "PreToolUse"; permissionDecision: "allow" | "deny" | "ask"; permissionDecisionReason?: string; updatedInput?: Record<string, unknown> } };
type Record_ = { decision: "allow" | "deny" | "ask"; reason?: string; permission?: ToolPermission; pending?: Promise<Decision>; controller: AbortController };

/**
 * Pi's two dialog methods (`ctx.ui.select` / `ctx.ui.input`) for a Cypher tool on this runtime
 * (`ask_user`, tools/ask-user.ts): each leaves as one `policyAsk` carrying exactly the question
 * the Pi harness builds from Pi's `extension_ui_request` (crates/harness/src/pi/session/ui.rs
 * `bridge_ui_request`): `select` → header = the title, options; `input` → no options, header
 * "Optional comment" when the title lists the selected option(s), else "Your answer". So the
 * clients' dialog (and its comment stage) is the one they show for Pi.
 */
export function dialogUi(ask: Ask, toolUseId: string | null): DialogUi {
  const one = async (method: "select" | "input", title: string, options: string[], signal: AbortSignal | undefined, timeout: number | undefined): Promise<string | undefined> => {
    const { text, permission } = permissionPrompt(title);
    const header = method === "select" ? text : text.includes("Selected option:") || text.includes("Selected options:") ? "Optional comment" : "Your answer";
    // Pi resolves a dialog with a timeout to its default (cancelled) and the harness withdraws the question then.
    const signals = [signal, timeout && timeout > 0 ? AbortSignal.timeout(timeout) : undefined].filter((item): item is AbortSignal => Boolean(item));
    const labels = await ask({ id: "", header, question: text, options, multiSelect: false, ...(permission ? { permission } : {}) }, toolUseId, signals.length > 1 ? AbortSignal.any(signals) : signals[0]);
    const picked = labels?.[0];
    if (picked === undefined) return undefined;
    // A select has no empty option: an empty label cancels it; an input's empty text is a real answer (a skipped comment).
    return method === "select" && picked === "" ? undefined : picked;
  };
  return {
    select: (title, options, opts) => one("select", title, options, opts?.signal, opts?.timeout),
    input: (title, _placeholder, opts) => one("input", title, [], opts?.signal, opts?.timeout),
  };
}

export interface ClaudeHostInit {
  cwd: string;
  /** The chat's one Permissions (made on first use). */
  permissions: () => Permissions;
  ask: Ask;
  /** A passing notice for the chat (Pi's ctx.ui.notify). */
  notify?: (text: string, level: "info" | "warning") => void;
  /** The conversation so far (user texts, tool calls), in Pi's entry shape. */
  branch: () => readonly HostEntry[];
  /** The judge: one completion from a tool-less model call. */
  complete?: RequestHost["complete"];
  /** Stop the turn (Query.interrupt()). */
  abort?: () => void;
  /** The owner's MCP servers' names (their tools' `mcp__<server>__` prefix). */
  servers?: readonly string[];
  /** The chat's model now, for the permission card's "Requested by". */
  model?: () => string | undefined;
  /** The runtime's name for the card's "Requested by" (the agy adapter reuses this one): Claude Code by default. */
  runtime?: string;
}

export class ClaudePolicy {
  readonly init: ClaudeHostInit;
  private records = new Map<string, Record_>();

  constructor(init: ClaudeHostInit) {
    this.init = init;
  }

  /** One call's host (policy/host.ts `RequestHost`): dialogs leave as `policyAsk`. */
  request(signal: AbortSignal | undefined, toolUseId: string | undefined, onAsk?: () => void): RequestHost {
    const { init } = this;
    // A task grant lasts until the user's next message (as the Pi adapter's requestContext).
    try {
      init.permissions().setTurn(init.branch() as never);
    } catch {
      // Not made yet: the next call's reload brings it up to date.
    }
    return {
      toolCallId: toolUseId,
      cwd: init.cwd,
      hasUI: true,
      requester: { runtime: init.runtime ?? "Claude Code", ...(init.model?.() ? { model: init.model() } : {}) },
      signal,
      branch: () => init.branch(),
      complete: init.complete,
      abort: init.abort,
      ui: {
        async select(title, options, opts) {
          onAsk?.();
          const { text, permission } = permissionPrompt(String(title));
          const question: Question = { id: "", header: text.split("\n")[0], question: text, options: [...options], multiSelect: false, ...(permission ? { permission } : {}) };
          const labels = await init.ask(question, toolUseId ?? null, opts?.signal ?? signal);
          return labels?.[0];
        },
        notify(message, type) {
          init.notify?.(String(message), type === "info" ? "info" : "warning");
        },
      },
    };
  }

  /** Whether PreToolUse decided (or is deciding) this call: the agy runtime's fail-closed checks read it. */
  has(toolUseId: string): boolean {
    return this.records.has(toolUseId);
  }

  /** What the policy recorded for a call (ToolResult.permission), and a Cypher tool's own record from its result. */
  permissionOf(toolUseId: string): ToolPermission | undefined {
    return this.records.get(toolUseId)?.permission;
  }
  recordResult(toolUseId: string, permission: PermissionRecord | undefined): void {
    if (!permission) return;
    const record = this.records.get(toolUseId) ?? { decision: "allow" as const, controller: new AbortController() };
    record.permission = permission as ToolPermission;
    this.records.set(toolUseId, record);
  }
  forget(toolUseId: string): void {
    this.records.delete(toolUseId);
  }

  /** Withdraw every owner question still open (interrupt, close). */
  withdrawAll(): void {
    for (const record of this.records.values()) if (record.pending) record.controller.abort();
  }

  /** The SDK's PreToolUse hook callback. */
  preToolUse = async (input: any, toolUseID: string | undefined, _options?: { signal?: AbortSignal }): Promise<HookOutput | Record<string, never>> => {
    if (input?.hook_event_name !== "PreToolUse") return {};
    const id = toolUseID ?? input.tool_use_id ?? "";
    const name: string = input.tool_name;
    const toolInput = (input.tool_input ?? {}) as Record<string, unknown>;
    const controller = new AbortController();
    let asked!: () => void;
    const firstAsk = new Promise<"ask">((resolve) => (asked = () => resolve("ask")));
    const decision = this.decide(name, toolInput, this.request(controller.signal, id, asked)).catch(
      (error): Decision => ({ ok: false, reason: `Permission check failed: ${error instanceof Error ? error.message : String(error)}` }),
    );
    const first = await Promise.race([decision, firstAsk]);
    if (first === "ask") {
      this.records.set(id, { decision: "ask", pending: decision, controller });
      return { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "ask" } };
    }
    return this.settle(id, first, controller);
  };

  private settle(id: string, decision: Decision, controller: AbortController): HookOutput {
    if (decision.ok) {
      this.records.set(id, { decision: "allow", controller, ...(decision.permission ? { permission: decision.permission } : {}) });
      return { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "allow", ...(decision.updatedInput ? { updatedInput: decision.updatedInput } : {}) } };
    }
    this.records.set(id, { decision: "deny", reason: decision.reason, controller, permission: decision.permission ?? { outcome: "denied", scope: "rule" } });
    if (decision.abort) this.init.abort?.();
    return { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: decision.reason } };
  }

  /** The SDK's canUseTool: only reached after the hook's `ask` (or CC's own rules, which never decide here). */
  canUseTool = async (_toolName: string, input: Record<string, unknown>, options: { signal?: AbortSignal; toolUseID?: string }): Promise<{ behavior: "allow"; updatedInput: Record<string, unknown> } | { behavior: "deny"; message: string; interrupt?: boolean }> => {
    const id = options?.toolUseID ?? "";
    const record = this.records.get(id);
    if (!record) return { behavior: "deny", message: "Permission denied: this call was not checked by Cypher's permission policy." };
    if (record.pending) {
      const onAbort = () => record.controller.abort();
      // A signal that is already aborted never fires its event: withdraw at once.
      if (options.signal?.aborted) onAbort();
      else options.signal?.addEventListener("abort", onAbort, { once: true });
      try {
        const decision = await record.pending;
        record.pending = undefined;
        if (decision.ok) {
          record.decision = "allow";
          if (decision.permission) record.permission = decision.permission;
          return { behavior: "allow", updatedInput: decision.updatedInput ?? input };
        }
        record.decision = "deny";
        record.reason = decision.reason;
        record.permission = decision.permission ?? { outcome: "denied" };
        return { behavior: "deny", message: decision.reason, ...(decision.abort ? { interrupt: true } : {}) };
      } finally {
        options.signal?.removeEventListener("abort", onAbort);
      }
    }
    if (record.decision === "allow") return { behavior: "allow", updatedInput: input };
    return { behavior: "deny", message: record.reason ?? "Permission denied." };
  };

  /** One call's decision, by tool (see the header). */
  async decide(name: string, input: Record<string, unknown>, host: RequestHost): Promise<Decision> {
    if (name.startsWith(CYPHER_PREFIX)) return { ok: true };
    if (name === "TodoWrite") return { ok: true };
    if (name === "Read") return this.files("read", [{ capability: "read", path: String(input.file_path ?? "") }], host);
    if (name === "Glob") return this.files("find", [{ capability: "read", path: typeof input.path === "string" && input.path ? input.path : "." }], host);
    if (name === "Artifact") return this.artifact(input, host);
    const artifact = artifactTool(name);
    if (!artifact && name.startsWith(ARTIFACTS_PREFIX)) return { ok: false, reason: `Permission denied: ${name} is not in Cypher's table of Claude Artifacts tools.`, permission: { outcome: "denied" } };
    // An Artifacts tool the table keeps off is never offered (`disallowedTools`); should one come anyway, it is refused.
    if (artifact && !artifact.use) return { ok: false, reason: `Permission denied: ${name} is not offered in Cypher chats (${artifact.off}).`, permission: { outcome: "denied" } };
    if (artifact && asksEveryCall(artifact.use!)) return this.artifactTool(name, artifact, input, host);
    return this.tool(name, input, host);
  }

  /** A Claude Artifacts tool that publishes, deletes or reads another person's page: the owner decides every call (D4). */
  private async artifactTool(name: string, row: ArtifactTool, input: Record<string, unknown>, host: RequestHost): Promise<Decision> {
    const st = this.init.permissions();
    const subject = [input.artifact_title, input.title, input.slug].find((value) => typeof value === "string" && value) as string | undefined;
    const held: FloorHit = { id: "owner-rule", reason: ASK_REASONS[row.use as keyof typeof ASK_REASONS], detail: subject ?? row.name };
    const outcome = await st.requestToolUse(name, input, host, { held, asksEveryCall: true });
    return outcome.ok ? { ok: true, permission: { outcome: "allowed", scope: "once" } } : { ok: false, reason: outcome.reason, permission: { outcome: "denied" } };
  }

  /** As tools/checked-tools.ts `guarded`, for a built-in that runs in CC (no checked operations after it). */
  protected async files(tool: string, requests: { capability: "read" | "write"; path: string }[], host: RequestHost): Promise<Decision> {
    const st = this.init.permissions();
    await st.syncLevel();
    if (!st.enforcing) {
      if (!st.floorOnly) return { ok: true };
      const held = await st.fullAccessFiles(requests, { tool, toolCallId: host.toolCallId }, host);
      return held.ok ? { ok: true } : { ok: false, reason: held.reason };
    }
    const auth = await st.authorize(requests, { tool, toolCallId: host.toolCallId }, host);
    if (!auth.ok) return { ok: false, reason: auth.reason, permission: { outcome: "denied" }, abort: auth.abort };
    return { ok: true, ...(auth.record ? { permission: auth.record as ToolPermission } : {}) };
  }

  /** As the Pi adapter's `tool_call` gate for MCP and extension tools. */
  protected async tool(name: string, input: Record<string, unknown>, host: RequestHost): Promise<Decision> {
    const st = this.init.permissions();
    await st.syncLevel();
    if (!st.enforcing) {
      if (!st.floorOnly) return { ok: true };
      const held = await st.fullAccessTool(name, input, host);
      return held.ok ? { ok: true } : { ok: false, reason: held.reason, abort: held.abort };
    }
    const server = this.serverOf(name);
    const decision = toolOverride(st.config, name, server);
    const held = decision === "allow" ? await st.gateTool("tool:setting", name, input) : undefined;
    if (decision === "allow" && !held) return { ok: true };
    if (decision === "deny") return { ok: false, reason: `Permission denied: the ${name} tool is disabled by the permission settings.` };
    const outcome = await st.requestToolUse(name, input, host, held ? { held } : {});
    return outcome.ok ? { ok: true } : { ok: false, reason: outcome.reason, permission: { outcome: "denied" }, abort: outcome.abort };
  }

  /** Artifact publishes to (or deletes from) claude.ai: the owner decides every call (D4). */
  private async artifact(input: Record<string, unknown>, host: RequestHost): Promise<Decision> {
    const st = this.init.permissions();
    const deleting = input.action === "delete";
    const target = String((deleting ? input.url : input.file_path) ?? "");
    const held: FloorHit = {
      id: "owner-rule",
      reason: deleting ? "it deletes an artifact published on claude.ai" : "it publishes a file on claude.ai, outside this machine",
      detail: target || "Artifact",
    };
    const shown = Object.fromEntries(Object.entries(input).filter(([key]) => !key.startsWith("__artifact")));
    const outcome = await st.requestToolUse("Artifact", shown, host, { held, asksEveryCall: true });
    return outcome.ok ? { ok: true, permission: { outcome: "allowed", scope: "once" } } : { ok: false, reason: outcome.reason, permission: { outcome: "denied" } };
  }

  private serverOf(name: string): string | undefined {
    if (!name.startsWith("mcp__")) return undefined;
    const sanitize = (server: string) => server.replace(/[^A-Za-z0-9_]/g, "_");
    const listed = (this.init.servers ?? []).filter((server) => name.startsWith(`mcp__${sanitize(server)}__`)).sort((a, b) => b.length - a.length)[0];
    return listed ?? name.slice(5).split("__")[0];
  }
}

/** The staged sidecar of a chat with no Claude Code session yet, in CC's project folder (Rust's `transcript::staged_sidecar_file`). */
export function stagedSidecarName(chatId: string): string | undefined {
  return /^[A-Za-z0-9_-]+$/.test(chatId) ? `cypher-chat-${chatId}.cypher.jsonl` : undefined;
}

function readSidecar(path: string): { type: string; data: unknown }[] {
  if (!existsSync(path)) return [];
  const entries: { type: string; data: unknown }[] = [];
  for (const line of readFileSync(path, "utf8").split("\n")) {
    if (!line.trim()) continue;
    try {
      const entry = JSON.parse(line);
      entries.push({ type: entry.type, data: entry.data });
    } catch {
      // A torn last line: the rest stands.
    }
  }
  return entries;
}

function writeSidecar(path: string, entry: { type: string; data: unknown }): void {
  mkdirSync(dirname(path), { recursive: true });
  appendFileSync(path, `${JSON.stringify({ ...entry, time: new Date().toISOString() })}\n`);
}

/**
 * The chat's host (policy/host.ts `ChatHost`): custom entries go to a per-chat sidecar JSONL
 * next to CC's transcript (§5.1), held in memory until the session id (and so the file) is known.
 * A chat with no session yet stages them in its own file meanwhile (`stage`).
 */
export class ClaudeChatHost implements ChatHost {
  private path: string | undefined;
  private staged: string | undefined;
  private buffered: { type: string; data: unknown }[] = [];
  private entries: HostEntry[] = [];
  private readonly conversation: () => readonly HostEntry[];

  constructor(conversation: () => readonly HostEntry[]) {
    this.conversation = conversation;
  }

  /**
   * A chat with no Claude Code session yet (a `/scripts off` or `/orchestrate on` before its
   * first prompt): its entries also go to `path`, the chat's staged sidecar
   * (`stagedSidecarName`), so the engine's `/` menu reads them and the chat's next driver gets them
   * back; `attach` moves them into the session's sidecar and removes the file.
   */
  stage(path: string): void {
    if (this.path || this.staged) return;
    this.staged = path;
    for (const entry of readSidecar(path)) {
      this.entries.push({ type: "custom", customType: entry.type, data: entry.data });
      this.buffered.push(entry);
    }
  }

  /**
   * The sidecar's path, once known: earlier entries are read back (resume) and the buffered ones
   * written. `carried`: the file is a fork's copy of the sidecar already read (the driver copied
   * it at init), so its entries are not read twice.
   */
  attach(path: string, options: { carried?: boolean } = {}): void {
    if (this.path === path) return;
    const reread = !(options.carried && this.path);
    this.path = path;
    if (reread) for (const entry of readSidecar(path)) this.entries.push({ type: "custom", customType: entry.type, data: entry.data });
    const pending = this.buffered;
    this.buffered = [];
    for (const entry of pending) writeSidecar(path, entry);
    if (this.staged) {
      try {
        rmSync(this.staged, { force: true });
      } catch (error) {
        process.stderr.write(`claude-driver: the staged sidecar could not be removed: ${String(error)}\n`);
      }
      this.staged = undefined;
    }
  }

  appendEntry(type: string, data: unknown): void {
    this.entries.push({ type: "custom", customType: type, data });
    if (this.path) return writeSidecar(this.path, { type, data });
    this.buffered.push({ type, data });
    if (this.staged) writeSidecar(this.staged, { type, data });
  }

  transcript(): readonly HostEntry[] {
    return [...this.entries, ...this.conversation()];
  }

  ownerWordsNow = async () => {
    const reply = await engineCall<{ words?: unknown }>("OwnerWords");
    return reply?.words ? parseOwnerWords(JSON.stringify(reply.words)) : undefined;
  };

  levelNow = async () => {
    const reply = await engineCall<{ level?: unknown }>("PermissionLevel");
    return typeof reply?.level === "string" ? reply.level : undefined;
  };
}

/** One call on the engine's agent socket, as the Pi adapter makes it; undefined when the engine can't be asked. */
async function engineCall<T>(method: string): Promise<T | undefined> {
  const chatId = process.env.CYPHER_CHAT_ID;
  const module = process.env.CYPHER_ENGINE_CLIENT_MODULE;
  if (!chatId || !module) return undefined;
  let client: { call(method: string, params?: unknown, options?: { timeoutMs?: number }): Promise<T | undefined>; close(): void } | undefined;
  try {
    const { connectEngine } = await import(pathToFileURL(module).href);
    client = await connectEngine({ timeoutMs: 2000 });
    return await client!.call(method, { chatId }, { timeoutMs: 3000 });
  } catch {
    return undefined;
  } finally {
    client?.close();
  }
}

/** Permissions for a Claude chat, as the Pi extension makes them; with permission control off, nothing is enforced (as Pi without the extension). */
export function chatPermissions(init: { agentDir: string; cwd: string; enabled: boolean }): Permissions {
  return new Permissions({
    agentDir: init.agentDir,
    chatId: process.env.CYPHER_CHAT_ID || undefined,
    cwd: init.cwd,
    levelEnv: process.env.CYPHER_PERMISSION_LEVEL,
    ownerWords: parseOwnerWords(process.env.CYPHER_OWNER_WORDS),
    // A fresh agent dir gets Pi's ripgrep before the first sensitive-file index (as on Pi).
    fetchRipgrep: piRipgrepFetch(),
    ...(init.enabled ? {} : { landstrip: { available: false } }),
  } as never);
}
