/**
 * The messaging channel between a parent chat and its running subagents
 * (docs/design/runtimes.md §6.4): `send_message`, `read_inbox` and
 * `reply_message` in a child, `send_message` and `reply_message` in the
 * parent, and the parent's router. Ported from pi-agent-squad 0.9.0's
 * `message.ts`, `wait-graph.ts` and `active-runs.ts` when Pi's subagents moved
 * onto the shared tool (D5): the file channel, its hardening, the router's
 * retry and expiry rules and every text the model reads are unchanged; the
 * tools are shared-module descriptors (`tool.ts`) instead of Pi registrations,
 * and a routed message reaches a child chat through its session handle
 * (`subagent-host.ts`, a steer), never a local process (pi-agent-squad's
 * resident pool is not kept: every subagent is a Cypher child chat).
 *
 * Node builtins only; tests: subagent-messages.test.mjs.
 */
import * as fs from "node:fs";
import * as path from "node:path";
import { randomUUID } from "node:crypto";

import type { CypherTool, ToolResult } from "./tool.ts";
import { currentSessionContext, sessionEnv } from "../session-context.ts";

// ============================================================================
// Generic messaging system (no identity concept at the bottom layer)
//
// Two parties communicate: `main` (the main agent) and any subagent. Identity
// is defined entirely by each agent's prompt.
// Messages = file channel + polling. Every file lives in the SENDER's channel
// directory; the main-side router scans the tree and delivers:
//   send_message  -> <root>/<runId>/<sender>/<idx>/requests/<msgId>.json
//   reply_message -> <root>/<runId>/<sender>/<idx>/replies/<msgId>.json
//                    (written back into the ORIGINAL sender's channel)
// Channel semantics that follow from this:
//   requests/ = this channel's OUTBOX (messages it sent)
//   replies/  = this channel's INBOX (answers addressed to it)
//   a request file whose `to` is this channel is also inbox content
// Main-side routing: to === "main" -> inject into main session; otherwise
// forward to the target subagent's live run (its child chat).
// ============================================================================

// ---- env vars (injected when a subagent is spawned) ----
export const ENV_CHANNEL_ROOT = "PI_SUBAGENT_CHANNEL_ROOT";
export const ENV_RUN_ID = "PI_SUBAGENT_RUN_ID";
export const ENV_AGENT = "PI_SUBAGENT_AGENT";
export const ENV_CHILD_INDEX = "PI_SUBAGENT_CHILD_INDEX";
export const ENV_ROLE = "PI_SUBAGENT_ROLE";
export const ROLE_MAIN = "main";
export const ROLE_CHILD = "child";

/** Generic address of the main agent (no identity semantics, just "the main session") */
export const MAIN_AGENT = "main";

export const TOOL_SEND = "send_message";
export const TOOL_READ = "read_inbox";
export const TOOL_REPLY = "reply_message";

const REQUESTS_DIR = "requests";
const REPLIES_DIR = "replies";
const MAX_MESSAGE_BYTES = 64 * 1024;
const DEFAULT_WAIT_TIMEOUT_MS = 6 * 60 * 60 * 1000;
const DEFAULT_ROUTE_TIMEOUT_SECONDS = 6 * 60 * 60;
const MIN_ROUTE_TIMEOUT_SECONDS = 10;
const MAX_ROUTE_TIMEOUT_SECONDS = 3 * 24 * 60 * 60;
const CHANNEL_POLL_MS = 500;
const REPLY_POLL_MS = 250;

// Delivery retry: a failing delivery must never be treated as success, but it
// also must not spin on every 500ms poll forever. Retries back off, and a
// permanently undeliverable message is dropped (file removed, waiter released).
const MAX_DELIVERY_ATTEMPTS = 5;
const RETRY_BACKOFF_BASE_MS = 1000;
const RETRY_BACKOFF_MAX_MS = 60 * 1000;

// Bookkeeping for already-delivered message ids is bounded and expires, so a
// long-lived main process cannot accumulate state forever.
const SEEN_TTL_MS = 60 * 60 * 1000;
const SEEN_MAX_ENTRIES = 4096;
const SEEN_SWEEP_INTERVAL_MS = 60 * 1000;

// Channel-tree janitor (main side). It only removes content nobody can still
// be waiting for, and only prunes directories that are completely empty.
const SWEEP_INTERVAL_MS = 60 * 1000;
/** After the longest possible wait window plus margin, no reply waiter exists. */
const REPLY_ORPHAN_TTL_MS = (MAX_ROUTE_TIMEOUT_SECONDS + 24 * 60 * 60) * 1000;
/** Unparseable files and leftover atomic-write temp files get a grace window. */
const JUNK_FILE_TTL_MS = 60 * 60 * 1000;

export interface MessageRequest {
	type: "pi.message.request";
	id: string;
	createdAt: number;
	from: string; // sender: main or a runtime subagent address
	to: string; // target: main, logical name, or runtime address
	content: string;
	expectsReply: boolean;
	expiresAt?: number;
	timeoutMs?: number;
	requestFile: string;
	// sender's channel location (so a reply can be written back)
	fromRunId: string;
	fromAgent: string;
	fromChildIndex: number;
}

export interface MessageReply {
	type: "pi.message.reply";
	messageId: string;
	content: string;
	timestamp: number;
	/** who wrote the reply (the original request's `to`), when known */
	from?: string;
}

function safeSegment(value: string): string {
	const safe = value.replace(/[^\w.-]+/g, "_");
	if (safe === "." || safe === "..") return `_${safe.replace(/\./g, "")}`;
	return safe || "_";
}

/** Channel directory of one agent instance */
export function channelDir(root: string, runId: string, agent: string, childIndex: number): string {
	if (!Number.isInteger(childIndex) || childIndex < 0 || childIndex > 1_000_000) {
		throw new Error(`Invalid child index: ${childIndex}`);
	}
	return path.join(root, safeSegment(runId), safeSegment(agent), String(childIndex));
}

function requestPath(dir: string, id: string): string {
	return path.join(dir, REQUESTS_DIR, `${safeSegment(id)}.json`);
}
function replyPath(dir: string, id: string): string {
	return path.join(dir, REPLIES_DIR, `${safeSegment(id)}.json`);
}

export function ensureDir(dir: string): void {
	// macOS commonly exposes /var as a system symlink (/private/var), so
	// validating every ancestor would reject otherwise safe channel paths.
	fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
	const st = fs.lstatSync(dir);
	if (st.isSymbolicLink() || !st.isDirectory()) {
		throw new Error(`Message channel path is not a real directory: ${dir}`);
	}
}

// ============================================================================
// Channel-root hardening
//
// The root may live under a predictable /tmp path. A predictable, world
// readable/writable directory lets another user pre-plant a symlink and
// capture or tamper with messages. Creation is therefore always private
// (0700), symlinked or foreign-owned roots are refused, and an existing root
// owned by us is tightened.
// ============================================================================

function statRootSafe(root: string): fs.Stats | undefined {
	try {
		// lstat: never follow a symlink planted at the root path
		return fs.lstatSync(root);
	} catch {
		return undefined;
	}
}

function rootOwnershipError(root: string): Error | undefined {
	if (typeof process.getuid !== "function") return undefined;
	const st = statRootSafe(root);
	if (st && st.uid !== process.getuid()) {
		return new Error(`Message channel root "${root}" is owned by another user; refusing to use it.`);
	}
	return undefined;
}

/**
 * Create/verify the channel root for the main side. Prefer this over a raw
 * `fs.mkdirSync(root, { recursive: true })`: it is private from the start,
 * refuses symlinked or foreign-owned roots, and tightens a pre-existing root.
 */
export function ensureChannelRoot(root: string): void {
	const st = statRootSafe(root);
	if (!st) {
		// Fresh creation: mode is capped by the umask, never widened.
		fs.mkdirSync(root, { recursive: true, mode: 0o700 });
		const created = statRootSafe(root);
		if (!created || created.isSymbolicLink() || !created.isDirectory()) {
			throw new Error(`Channel root "${root}" could not be created as a real directory.`);
		}
		const ownership = rootOwnershipError(root);
		if (ownership) throw ownership;
		try {
			fs.chmodSync(root, 0o700);
		} catch {
			throw new Error(`Channel root "${root}" could not be locked down.`);
		}
		return;
	}
	if (st.isSymbolicLink() || !st.isDirectory()) {
		throw new Error(`Channel root "${root}" exists but is not a real directory.`);
	}
	const ownership = rootOwnershipError(root);
	if (ownership) throw ownership;
	if ((st.mode & 0o077) !== 0) {
		try {
			fs.chmodSync(root, 0o700);
		} catch {
			throw new Error(`Channel root "${root}" is group/world accessible and could not be locked down.`);
		}
	}
}

/** Best-effort root hardening for child processes (the main side owns the root). */
const hardenedRoots = new Set<string>();
function hardenChannelRoot(root: string): void {
	if (hardenedRoots.has(root)) return;
	const st = statRootSafe(root);
	if (!st) return; // not created yet; ensureDir creates it privately on first write
	if (st.isSymbolicLink()) {
		throw new Error(`Message channel root "${root}" is a symlink; refusing to use it.`);
	}
	const ownership = rootOwnershipError(root);
	if (ownership) throw ownership;
	if ((st.mode & 0o077) !== 0) {
		try {
			fs.chmodSync(root, 0o700);
		} catch {
			/* best effort: the main side enforces this on its own root */
		}
	}
	hardenedRoots.add(root);
}

function writeAtomic(filePath: string, data: string): void {
	// Write to a temp file in the same directory and rename, so concurrent
	// readers never observe a partially written JSON file.
	const tmp = `${filePath}.${process.pid}.${randomUUID().slice(0, 8)}.tmp`;
	try {
		fs.writeFileSync(tmp, data, { encoding: "utf-8", mode: 0o600 });
		fs.renameSync(tmp, filePath);
	} catch (e) {
		try {
			fs.unlinkSync(tmp);
		} catch {
			/* ignore */
		}
		throw e;
	}
}

// ============================================================================
// Tolerant filesystem helpers (concurrent cleanup must not break scans)
// ============================================================================

function listDirSafe(dir: string): string[] {
	try {
		return fs.readdirSync(dir);
	} catch {
		return []; // vanished or unreadable between listing levels
	}
}

function isDirectorySafe(p: string): boolean {
	try {
		return fs.lstatSync(p).isDirectory();
	} catch {
		return false; // removed concurrently or unreadable
	}
}

function fileAgeMs(file: string, now: number): number {
	try {
		return now - fs.statSync(file).mtimeMs;
	} catch {
		return Number.POSITIVE_INFINITY; // already gone: nothing to clean
	}
}

function unlinkQuiet(file: string): void {
	try {
		fs.unlinkSync(file);
	} catch {
		/* already removed */
	}
}

function pruneEmptyDir(dir: string): void {
	try {
		// rmdirSync only removes empty directories, so this cannot race away
		// files that a live process created in the meantime.
		fs.rmdirSync(dir);
	} catch {
		/* not empty, gone, or not ours */
	}
}

function isValidRequest(value: unknown): value is MessageRequest {
	if (!value || typeof value !== "object") return false;
	const req = value as MessageRequest;
	return (
		req.type === "pi.message.request" &&
		typeof req.id === "string" &&
		req.id.length > 0 &&
		typeof req.createdAt === "number" &&
		Number.isFinite(req.createdAt) &&
		typeof req.from === "string" &&
		typeof req.to === "string" &&
		typeof req.content === "string" &&
		typeof req.expectsReply === "boolean" &&
		(req.expiresAt === undefined || (typeof req.expiresAt === "number" && Number.isFinite(req.expiresAt))) &&
		(req.timeoutMs === undefined || (typeof req.timeoutMs === "number" && Number.isFinite(req.timeoutMs) && req.timeoutMs >= 0)) &&
		typeof req.fromRunId === "string" &&
		typeof req.fromAgent === "string" &&
		Number.isInteger(req.fromChildIndex) &&
		req.fromChildIndex >= 0 &&
		req.fromChildIndex <= 1_000_000
	);
}

/** Tool results in this file carry no structured details. */
function textResult(text: string): ToolResult {
	return { content: [{ type: "text", text }], details: undefined };
}

// ============================================================================
// Message client (shared by subagents and the main agent)
// ============================================================================

interface ClientMeta {
	root: string;
	runId: string;
	agent: string;
	childIndex: number;
}

function readClientMeta(env: NodeJS.ProcessEnv = sessionEnv()): ClientMeta | undefined {
	const root = env[ENV_CHANNEL_ROOT]?.trim();
	const runId = env[ENV_RUN_ID]?.trim();
	const agent = env[ENV_AGENT]?.trim();
	const rawIndex = env[ENV_CHILD_INDEX]?.trim();
	if (!root || !runId || !agent || rawIndex === undefined || !/^\d+$/.test(rawIndex)) return undefined;
	return { root, runId, agent, childIndex: Number(rawIndex) };
}

// Message ids with a live local reply waiter. `read_inbox` must not consume
// reply files out from under a concurrent send_message(wait=true) call.
const standaloneReplyWaits = new Set<string>();
function activeReplyWaits(): Set<string> {
	return currentSessionContext()?.activeReplyWaits ?? standaloneReplyWaits;
}

function waitForReply(dir: string, messageId: string, deadline: number, signal?: AbortSignal): Promise<string> {
	return new Promise((resolve, reject) => {
		const waits = activeReplyWaits();
		waits.add(messageId);
		const file = replyPath(dir, messageId);
		let timer: ReturnType<typeof setTimeout> | undefined;
		const cleanup = () => {
			waits.delete(messageId);
			if (timer) clearTimeout(timer);
		};
		const tick = () => {
			if (signal?.aborted) {
				cleanup();
				reject(new Error("Message wait cancelled."));
				return;
			}
			if (Date.now() > deadline) {
				cleanup();
				reject(new Error("Timed out waiting for reply."));
				return;
			}
			try {
				if (fs.existsSync(file)) {
					const parsed = JSON.parse(fs.readFileSync(file, "utf-8")) as MessageReply;
					if (parsed.type === "pi.message.reply" && parsed.messageId === messageId && typeof parsed.content === "string") {
						try {
							fs.unlinkSync(file);
						} catch {
							/* concurrent consumer or already removed */
						}
						cleanup();
						resolve(parsed.content);
						return;
					}
				}
			} catch {
				/* transient read/parse issue; keep polling */
			}
			timer = setTimeout(tick, REPLY_POLL_MS);
		};
		tick();
	});
}

/** Send a message to any target (main or subagent); wait=true blocks for a reply */
async function sendMessageInternal(
	to: string,
	content: string,
	wait: boolean,
	timeoutMs: number,
	signal?: AbortSignal,
	env?: NodeJS.ProcessEnv,
): Promise<{ messageId: string; reply?: string }> {
	const meta = readClientMeta(env);
	if (!meta) throw new Error("Message channel is not available.");
	hardenChannelRoot(meta.root);
	const dir = channelDir(meta.root, meta.runId, meta.agent, meta.childIndex);
	ensureDir(path.join(dir, REQUESTS_DIR));
	ensureDir(path.join(dir, REPLIES_DIR));

	const messageId = randomUUID();
	const now = Date.now();
	const deadline = now + (wait ? timeoutMs : DEFAULT_WAIT_TIMEOUT_MS);
	const request: MessageRequest = {
		type: "pi.message.request",
		id: messageId,
		createdAt: now,
		from: meta.agent,
		to,
		content,
		expectsReply: wait,
		...(wait ? { expiresAt: deadline } : {}),
		timeoutMs,
		requestFile: requestPath(dir, messageId),
		fromRunId: meta.runId,
		fromAgent: meta.agent,
		fromChildIndex: meta.childIndex,
	};
	const serialized = JSON.stringify(request, null, "\t");
	if (Buffer.byteLength(serialized, "utf-8") > MAX_MESSAGE_BYTES) throw new Error("Message is too large.");
	writeAtomic(requestPath(dir, messageId), serialized);

	if (!wait) return { messageId };
	try {
		const reply = await waitForReply(dir, messageId, deadline, signal);
		return { messageId, reply };
	} catch (e) {
		// The wait failed (timeout/cancel): withdraw the request so the router
		// stops trying to deliver it. A reply written right after this race is
		// cleaned up by the inbox TTL sweep.
		try {
			fs.unlinkSync(requestPath(dir, messageId));
		} catch {
			/* router may already have consumed it */
		}
		throw e;
	}
}

/** Reply to a message (locate the sender from the message, write the reply back) */
function replyToMessage(root: string, messageId: string, content: string): boolean {
	hardenChannelRoot(root);
	const request = findRequestInTree(root, messageId);
	if (!request) return false;
	const senderDir = channelDir(root, request.fromRunId, request.fromAgent, request.fromChildIndex);
	ensureDir(path.join(senderDir, REPLIES_DIR));
	const reply: MessageReply = {
		type: "pi.message.reply",
		messageId,
		content,
		timestamp: Date.now(),
		from: request.to,
	};
	writeAtomic(replyPath(senderDir, messageId), JSON.stringify(reply, null, 2));
	// clean up the replied request
	if (request.requestFile) {
		try {
			fs.unlinkSync(request.requestFile);
		} catch {
			/* ignore */
		}
	}
	return true;
}

function findRequestInTree(root: string, messageId: string): MessageRequest | undefined {
	if (!isDirectorySafe(root)) return undefined;
	for (const run of listDirSafe(root)) {
		const runDir = path.join(root, run);
		if (!isDirectorySafe(runDir)) continue;
		for (const agent of listDirSafe(runDir)) {
			const agentDir = path.join(runDir, agent);
			if (!isDirectorySafe(agentDir)) continue;
			for (const idx of listDirSafe(agentDir)) {
				const reqDir = path.join(agentDir, idx, REQUESTS_DIR);
				if (!isDirectorySafe(reqDir)) continue;
				for (const f of listDirSafe(reqDir)) {
					if (f !== `${safeSegment(messageId)}.json`) continue;
					try {
						const requestFile = path.join(reqDir, f);
						const req = JSON.parse(fs.readFileSync(requestFile, "utf-8")) as MessageRequest;
						if (isValidRequest(req)) {
							req.requestFile = requestFile;
							return req;
						}
					} catch {
						/* torn or concurrently removed file */
					}
				}
			}
		}
	}
	return undefined;
}

// ============================================================================
// Channel tree janitor (main side)
// ============================================================================

function isDeliverableRequestFile(file: string): boolean {
	try {
		return isValidRequest(JSON.parse(fs.readFileSync(file, "utf-8")));
	} catch {
		return false;
	}
}

function sweepChannelDir(idxDir: string, now: number): void {
	const reqDir = path.join(idxDir, REQUESTS_DIR);
	for (const f of listDirSafe(reqDir)) {
		const file = path.join(reqDir, f);
		if (f.endsWith(".tmp")) {
			// leftover from a crashed atomic write
			if (fileAgeMs(file, now) > JUNK_FILE_TTL_MS) unlinkQuiet(file);
			continue;
		}
		if (!f.endsWith(".json")) continue;
		// Keep live requests, but clean expired or abandoned requests even when
		// their session is no longer active and no router will see them.
		if (isDeliverableRequestFile(file)) {
			try {
				const req = JSON.parse(fs.readFileSync(file, "utf-8")) as MessageRequest;
				const abandoned = req.expiresAt !== undefined
					? req.expiresAt < now
					: now - req.createdAt > REPLY_ORPHAN_TTL_MS;
				if (!abandoned) continue;
				unlinkQuiet(file);
				continue;
			} catch {
				/* fall through to stale-file cleanup */
			}
		}
		if (fileAgeMs(file, now) > JUNK_FILE_TTL_MS) unlinkQuiet(file);
	}
	const repliesDir = path.join(idxDir, REPLIES_DIR);
	for (const f of listDirSafe(repliesDir)) {
		const file = path.join(repliesDir, f);
		if (f.endsWith(".tmp")) {
			if (fileAgeMs(file, now) > JUNK_FILE_TTL_MS) unlinkQuiet(file);
			continue;
		}
		if (!f.endsWith(".json")) continue;
		// Unconsumed replies: once the longest possible wait window plus margin
		// has passed, no waiter can still be polling for them.
		if (fileAgeMs(file, now) > REPLY_ORPHAN_TTL_MS) unlinkQuiet(file);
	}
	for (const f of listDirSafe(idxDir)) {
		if (f === REQUESTS_DIR || f === REPLIES_DIR) continue;
		const file = path.join(idxDir, f);
		if (!isDirectorySafe(file) && fileAgeMs(file, now) > JUNK_FILE_TTL_MS) unlinkQuiet(file);
	}
}

function sweepChannelTree(root: string, now: number): void {
	if (!isDirectorySafe(root)) return;
	for (const run of listDirSafe(root)) {
		const runDir = path.join(root, run);
		if (!isDirectorySafe(runDir)) continue;
		for (const agent of listDirSafe(runDir)) {
			const agentDir = path.join(runDir, agent);
			if (!isDirectorySafe(agentDir)) continue;
			for (const idx of listDirSafe(agentDir)) {
				const idxDir = path.join(agentDir, idx);
				if (!isDirectorySafe(idxDir)) continue;
				sweepChannelDir(idxDir, now);
				pruneEmptyDir(path.join(idxDir, REQUESTS_DIR));
				pruneEmptyDir(path.join(idxDir, REPLIES_DIR));
				pruneEmptyDir(idxDir);
				pruneEmptyDir(agentDir);
			}
			pruneEmptyDir(runDir);
		}
	}
}

/** Sweep all session roots below a private base directory. */
export function sweepMessageRoots(base: string, now = Date.now()): void {
	if (!isDirectorySafe(base)) return;
	for (const session of listDirSafe(base)) {
		const root = path.join(base, session);
		if (!isDirectorySafe(root)) continue;
		sweepChannelTree(root, now);
		pruneEmptyDir(root);
	}
}

/** The messaging tools of a child (subagent): `send_message`, `read_inbox`, `reply_message`. */
export function childMessagingTools(env?: NodeJS.ProcessEnv): CypherTool[] {
	const resolveEnv = () => env ?? sessionEnv();
	return [
		{
			name: TOOL_SEND,
			label: "Send Message",
			description: [
				"Send a message to any target: to='main' reaches the main agent; use a logical agent name or an exact runtime address such as actor#01ab23cd for a subagent.",
				"wait=true (ask): block until the other party replies before continuing; wait=false (send): fire and forget.",
				"When running as a synchronous task, contact main with wait=false because main is waiting for the task to finish.",
				"Use it to ask/confirm with the main agent or another subagent instead of leaving notes in normal output.",
			].join(" "),
			parameters: {"type":"object","required":["to","content"],"properties":{"to":{"type":"string","description":"Target: main or a subagent name"},"content":{"type":"string","description":"Message content"},"wait":{"type":"boolean","description":"true=wait for a reply (default true)"},"timeoutSeconds":{"type":"integer","minimum":10,"maximum":259200,"description":"Reply timeout in seconds. Omit unless the user explicitly requested a time; default 21600s (6 hours)."}}},
			async handler(params: { to: string; content: string; wait?: boolean; timeoutSeconds?: number }, { signal }) {
				try {
					const timeoutMs =
						Math.min(
							MAX_ROUTE_TIMEOUT_SECONDS,
							Math.max(MIN_ROUTE_TIMEOUT_SECONDS, params.timeoutSeconds ?? DEFAULT_ROUTE_TIMEOUT_SECONDS),
						) * 1000;
					const { messageId, reply } = await sendMessageInternal(
						params.to,
						params.content,
						params.wait !== false,
						timeoutMs,
						signal,
						resolveEnv(),
					);
					if (reply !== undefined) {
						return textResult(`Reply from ${params.to}:\n${reply}`);
					}
					return textResult(`Sent message to ${params.to} (id ${messageId.slice(0, 8)})`);
				} catch (e) {
					return textResult(`Failed to send message: ${e instanceof Error ? e.message : String(e)}`);
				}
			},
		},
		{
			name: TOOL_READ,
			label: "Read Inbox",
			description: "Read messages that others sent you.",
			parameters: {"type":"object","properties":{}},
			async handler() {
				const meta = readClientMeta(resolveEnv());
				if (!meta) return textResult("Message channel is not available.");
				try {
					return textResult(readInbox(meta));
				} catch (e) {
					return textResult(`Failed to read inbox: ${e instanceof Error ? e.message : String(e)}`);
				}
			},
		},
		{
			name: TOOL_REPLY,
			label: "Reply Message",
			description: "Reply to a received message (message_id comes from the received message).",
			parameters: {"type":"object","required":["message_id","content"],"properties":{"message_id":{"type":"string","description":"The message id to reply to"},"content":{"type":"string","description":"Reply content"}}},
			async handler(params: { message_id: string; content: string }) {
				const meta = readClientMeta(resolveEnv());
				if (!meta) return textResult("Message channel is not available.");
				try {
					hardenChannelRoot(meta.root);
				} catch (e) {
					return textResult(`Message channel is not available: ${e instanceof Error ? e.message : String(e)}`);
				}
				if (!replyToMessage(meta.root, params.message_id, params.content)) {
					return textResult(`Message not found: ${params.message_id.slice(0, 8)}`);
				}
				return textResult(`Replied to ${params.message_id.slice(0, 8)}`);
			},
		},
	];
}

interface InboxEntry {
	sortKey: number;
	text: string;
	file?: string; // consumed (removed) after being reported
}

/**
 * A channel's inbound mail is the replies written back into this channel.
 * Request files are the sender's outbox and are consumed by the main router;
 * they are intentionally not exposed here. Reply files are consumed after
 * reporting so reads do not repeat; files that a concurrent send_message
 * (wait=true) is polling are left untouched.
 */
function readInbox(meta: ClientMeta): string {
	hardenChannelRoot(meta.root);
	const dir = channelDir(meta.root, meta.runId, meta.agent, meta.childIndex);
	const entries: InboxEntry[] = [];

	// 1) replies addressed to this channel
	const repliesDir = path.join(dir, REPLIES_DIR);
	for (const f of listDirSafe(repliesDir)) {
		if (!f.endsWith(".json")) continue;
		const id = f.slice(0, -".json".length);
		// A live wait owns this reply; let waitForReply consume it.
		if (activeReplyWaits().has(id)) continue;
		const file = path.join(repliesDir, f);
		try {
			const reply = JSON.parse(fs.readFileSync(file, "utf-8")) as MessageReply;
			if (reply.type !== "pi.message.reply" || typeof reply.content !== "string") throw new Error("malformed reply");
			entries.push({
				sortKey: typeof reply.timestamp === "number" ? reply.timestamp : 0,
				text: `- [${id.slice(0, 8)}] reply from ${reply.from ?? "unknown"} at ${new Date(
					typeof reply.timestamp === "number" ? reply.timestamp : Date.now(),
				).toISOString()}:\n${reply.content}`,
				file,
			});
		} catch {
			// torn/corrupt file: drop it so it cannot poison every future read
			unlinkQuiet(file);
		}
	}

	if (entries.length === 0) return "Inbox is empty.";
	entries.sort((a, b) => a.sortKey - b.sortKey);
	// Consume reported replies only after they were read successfully.
	for (const entry of entries) {
		if (entry.file) unlinkQuiet(entry.file);
	}
	return `Inbox (${entries.length} message${entries.length === 1 ? "" : "s"}):\n${entries.map((e) => e.text).join("\n")}`;
}

// ============================================================================
// Main-agent side: message router (poller)
// ============================================================================

export interface MessageRouterState {
	root: string;
	/** when to === "main": inject into the main session */
	onMainMessage: (msg: MessageRequest) => void;
	/** when to === some subagent: route to its live run */
	onChildMessage: (msg: MessageRequest, signal?: AbortSignal) => Promise<string> | string;
	matchesContext: (msg: MessageRequest) => boolean;
	/** notification hooks used by the main-side wait graph */
	onMessageReplied?: (msg: MessageRequest) => void;
	onMessageExpired?: (msg: MessageRequest) => void;
	/** a message was permanently dropped (expired or exhausted delivery retries) */
	onMessageDropped?: (msg: MessageRequest) => void;
}

export interface MessageRouter {
	start: () => void;
	dispose: () => void;
}

/** Scan the channel tree for all pending message requests */
export function scanMessages(root: string): MessageRequest[] {
	const out: MessageRequest[] = [];
	if (!isDirectorySafe(root)) return out;
	for (const run of listDirSafe(root)) {
		const runDir = path.join(root, run);
		if (!isDirectorySafe(runDir)) continue;
		for (const agent of listDirSafe(runDir)) {
			const agentDir = path.join(runDir, agent);
			if (!isDirectorySafe(agentDir)) continue;
			for (const idx of listDirSafe(agentDir)) {
				const reqDir = path.join(agentDir, idx, REQUESTS_DIR);
				if (!isDirectorySafe(reqDir)) continue;
				for (const f of listDirSafe(reqDir)) {
					if (!f.endsWith(".json")) continue;
					try {
						const req = JSON.parse(fs.readFileSync(path.join(reqDir, f), "utf-8")) as MessageRequest;
						if (isValidRequest(req)) {
							req.requestFile = path.join(reqDir, f);
							out.push(req);
						}
					} catch {
						/* torn or concurrently removed file: skip only this file */
					}
				}
			}
		}
	}
	return out;
}

export function writeReply(dir: string, messageId: string, content: string, from?: string): void {
	ensureDir(path.join(dir, REPLIES_DIR));
	const reply: MessageReply = { type: "pi.message.reply", messageId, content, timestamp: Date.now(), ...(from ? { from } : {}) };
	writeAtomic(replyPath(dir, messageId), JSON.stringify(reply, null, 2));
}

export function removeRequestFile(msg: MessageRequest): void {
	try {
		if (msg.requestFile) fs.unlinkSync(msg.requestFile);
	} catch {
		/* ignore */
	}
}

/** Per-message router bookkeeping (replaces unbounded seen/inFlight sets) */
interface RouteState {
	attempts: number;
	/** earliest wall-clock time the next delivery attempt may start */
	nextAttemptAt: number;
	inFlight: boolean;
	/** set once delivery succeeded; kept for TTL/bounded dedup */
	deliveredAt?: number;
	/** Path is retained so delivered requests waiting for a reply stay deduped. */
	requestFile?: string;
	/** expiry handled; suppresses further delivery, seen marking, double notifies */
	expired?: boolean;
}

/** Retry-state entries are garbage once their backoff window is long past. */
const RETRY_ENTRY_TTL_MS = 10 * 60 * 1000;

function sweepRouteStates(routes: Map<string, RouteState>, now: number): void {
	// TTL: delivered ids only need to be remembered until their request file is
	// gone (handlers remove it); while the file lingers the entry keeps deduping
	// it. Entries waiting for a retry expire too: an entry whose backoff window
	// passed long ago without an attempt means its request file has left the
	// scan (replied, removed, filtered), so the state is garbage.
	for (const [id, st] of routes) {
		if (st.deliveredAt !== undefined) {
			if (
				(!st.requestFile || !fs.existsSync(st.requestFile)) &&
				now - st.deliveredAt > SEEN_TTL_MS
			) {
				routes.delete(id);
			}
		} else if (!st.inFlight && now - st.nextAttemptAt > RETRY_ENTRY_TTL_MS) {
			routes.delete(id);
		}
	}
	// Bound: evict oldest entries (Map preserves insertion order), never ones
	// whose delivery is still running.
	let overflow = routes.size - SEEN_MAX_ENTRIES;
	if (overflow > 0) {
		for (const [id, st] of routes) {
			if (st.inFlight) continue;
			if (st.deliveredAt !== undefined && st.requestFile && fs.existsSync(st.requestFile)) continue;
			routes.delete(id);
			if (--overflow <= 0) break;
		}
	}
}

/** Main agent creates a message router: poller scans, then splits main vs subagent */
export function createMessageRouter(state: MessageRouterState): MessageRouter {
	const routes = new Map<string, RouteState>();
	let poller: ReturnType<typeof setInterval> | undefined;
	let lastSweepAt = 0;

	const notifyDropped = (msg: MessageRequest): void => {
		(state.onMessageDropped ?? state.onMessageExpired)?.(msg);
	};

	/** Record a failed delivery attempt; drop the message after too many tries. */
	const failDelivery = (msg: MessageRequest, entry: RouteState, now: number): void => {
		entry.attempts += 1;
		if (entry.attempts >= MAX_DELIVERY_ATTEMPTS) {
			entry.expired = true;
			routes.delete(msg.id);
			notifyDropped(msg);
			if (msg.expectsReply) {
				try {
					const senderDir = channelDir(state.root, msg.fromRunId, msg.fromAgent, msg.fromChildIndex);
					writeReply(senderDir, msg.id, `[delivery error] Message could not be delivered after ${entry.attempts} attempts.`);
				} catch {
					/* best effort; the sender will eventually time out */
				}
			}
			removeRequestFile(msg);
			return;
		}
		const backoff = Math.min(RETRY_BACKOFF_MAX_MS, RETRY_BACKOFF_BASE_MS * 2 ** (entry.attempts - 1));
		entry.nextAttemptAt = now + backoff;
	};

	const expireMessage = (msg: MessageRequest, st: RouteState | undefined): void => {
		if (!st) {
			state.onMessageExpired?.(msg);
			removeRequestFile(msg);
			return;
		}
		// Notify at most once, even if a delivery is still in flight; the
		// running delivery keeps owning the entry until it settles.
		if (!st.expired) {
			st.expired = true;
			state.onMessageExpired?.(msg);
			removeRequestFile(msg);
		}
		if (!st.inFlight) routes.delete(msg.id);
	};

	const poll = () => {
		const now = Date.now();
		if (now - lastSweepAt >= SWEEP_INTERVAL_MS) {
			lastSweepAt = now;
			sweepRouteStates(routes, now);
			try {
				sweepChannelTree(state.root, now);
			} catch {
				/* janitor failures must never break routing */
			}
		}
		for (const msg of scanMessages(state.root)) {
			if (msg.expiresAt !== undefined && msg.expiresAt < now) {
				expireMessage(msg, routes.get(msg.id));
				continue;
			}
			const st = routes.get(msg.id);
			if (st?.inFlight) continue;
			if (st?.deliveredAt !== undefined) continue;
			if (st && now < st.nextAttemptAt) continue;
			if (!state.matchesContext(msg)) continue;
			const entry: RouteState = st ?? { attempts: 0, nextAttemptAt: 0, inFlight: false };
			entry.requestFile = msg.requestFile;
			routes.set(msg.id, entry);
			if (msg.to === MAIN_AGENT) {
				try {
					state.onMainMessage(msg);
					// A request to main remains on disk until reply_message is
					// called, so remember successful delivery to avoid injecting
					// it on every poll. Failed delivery is never marked seen; it
					// retries with backoff and is dropped after too many tries.
					entry.deliveredAt = now;
				} catch {
					failDelivery(msg, entry, now);
				}
			} else {
				entry.inFlight = true;
				void Promise.resolve()
					.then(() => state.onChildMessage(msg))
					.then(() => {
						// Do not mark delivered when the message expired while the
						// delivery was running: its request file is already gone.
						if (!entry.expired) entry.deliveredAt = Date.now();
					})
					.catch(() => {
						// Delivery failed: never mark seen. Retry with backoff, or
						// drop (and release waiters) once attempts are exhausted.
						if (!entry.expired) failDelivery(msg, entry, Date.now());
					})
					.finally(() => {
						entry.inFlight = false;
						// Delivered entries stay for TTL/bounded dedup and retrying
						// entries keep their attempts/backoff state (deleting them
						// would reset the backoff into a tight retry storm). Only
						// expiry leaves no residue: its request file is already gone.
						if (entry.expired && entry.deliveredAt === undefined) routes.delete(msg.id);
					});
			}
		}
	};

	return {
		start: () => {
			if (poller) return;
			poll();
			poller = setInterval(poll, CHANNEL_POLL_MS);
			poller.unref?.();
		},
		dispose: () => {
			if (poller) clearInterval(poller);
			poller = undefined;
		},
	};
}

/**
 * The parent's messaging tools (`send_message` + `reply_message`). `state` is
 * the live router's (none while no session runs: the channel is not ready).
 */
export function mainMessagingTools(state: () => MessageRouterState | undefined): CypherTool[] {
	// the main agent can also proactively message subagents
	return [
		{
			name: TOOL_SEND,
			label: "Send Message",
			description: [
				"Send a message to a subagent: to=<logical name> or an exact runtime address such as actor#01ab23cd. wait=true waits for its reply.",
				"The subagent processes the message and replies via reply_message. During a synchronous task, use wait=false when contacting main.",
			].join(" "),
			parameters: {"type":"object","required":["to","content"],"properties":{"to":{"type":"string","description":"Subagent name"},"content":{"type":"string","description":"Message content"},"wait":{"type":"boolean","description":"true=wait for a reply (default true)"},"timeoutSeconds":{"type":"integer","minimum":10,"maximum":259200,"description":"Task timeout in seconds. Omit unless the user explicitly requested a time; default 21600s (6 hours)."}}},
			async handler(params: { to: string; content: string; wait?: boolean; timeoutSeconds?: number }, { signal }) {
				const router = state();
				// the main agent has no child channel location; forward via the router
				const wait = params.wait !== false;
				const timeoutMs =
					Math.min(
						MAX_ROUTE_TIMEOUT_SECONDS,
						Math.max(MIN_ROUTE_TIMEOUT_SECONDS, params.timeoutSeconds ?? DEFAULT_ROUTE_TIMEOUT_SECONDS),
					) * 1000;
				const msg = router && findOrCreateProxyRequest(router.root, params.content, wait, timeoutMs);
				if (!router || !msg) {
					return textResult("Message channel is not ready.");
				}
				const routed = { ...msg, to: params.to };
				if (!wait) {
					void Promise.resolve(router.onChildMessage(routed)).catch(() => {
						/* fire-and-forget failures cannot be returned to this completed tool call */
					});
					return textResult(`Sent message to ${params.to}`);
				}
				try {
					const reply = await router.onChildMessage(routed, signal);
					return textResult(`Reply from ${params.to}:\n${reply}`);
				} catch (e) {
					return textResult(`Failed to message ${params.to}: ${e instanceof Error ? e.message : String(e)}`);
				}
			},
		},
		{
			name: TOOL_REPLY,
			label: "Reply Message",
			description: [
				"Reply to a message from a subagent. message_id comes from the received message (like message_id=xxx).",
				"After receiving a subagent message, use this tool; the content is sent back to the waiting subagent.",
			].join(" "),
			parameters: {"type":"object","required":["message_id","content"],"properties":{"message_id":{"type":"string","description":"The message id to reply to"},"content":{"type":"string","description":"Reply content"}}},
			async handler(params: { message_id: string; content: string }) {
				const router = state();
				const msg = router && findRequestInTree(router.root, params.message_id);
				if (!router || !msg) {
					return textResult(`Message not found: ${params.message_id.slice(0, 8)} (may already be handled)`);
				}
				const dir = channelDir(router.root, msg.fromRunId, msg.fromAgent, msg.fromChildIndex);
				writeReply(dir, msg.id, params.content, msg.to);
				removeRequestFile(msg);
				router.onMessageReplied?.(msg);
				return textResult(`Replied to ${msg.from}`);
			},
		},
	];
}

/** Proxy request for the main agent sending to a subagent (placeholder; routing actually delivers it) */
function findOrCreateProxyRequest(
	root: string,
	content: string,
	expectsReply: boolean,
	timeoutMs: number,
): MessageRequest | undefined {
	if (!root) return undefined;
	const now = Date.now();
	return {
		type: "pi.message.request",
		id: randomUUID(),
		createdAt: now,
		from: MAIN_AGENT,
		to: "",
		content,
		expectsReply,
		...(expectsReply ? { expiresAt: now + timeoutMs } : {}),
		timeoutMs,
		requestFile: "",
		fromRunId: "main",
		fromAgent: MAIN_AGENT,
		fromChildIndex: 0,
	};
}

// ============================================================================
// Wait graph (pi-agent-squad's wait-graph.ts): no agent synchronously waits on
// one that is already waiting on it.
// ============================================================================

export class MessageWaitGraph {
	private edges = new Map<string, Map<string, number>>();

	private findPath(from: string, to: string): string[] | undefined {
		const queue: string[][] = [[from]];
		const visited = new Set<string>([from]);
		while (queue.length > 0) {
			const path = queue.shift()!;
			const node = path[path.length - 1]!;
			if (node === to) return path;
			for (const next of this.edges.get(node)?.keys() ?? []) {
				if (visited.has(next)) continue;
				visited.add(next);
				queue.push([...path, next]);
			}
		}
		return undefined;
	}

	acquire(from: string, to: string): { release?: () => void; cycle?: string[] } {
		const pathBack = this.findPath(to, from);
		if (pathBack) return { cycle: [from, ...pathBack] };

		let targets = this.edges.get(from);
		if (!targets) {
			targets = new Map();
			this.edges.set(from, targets);
		}
		targets.set(to, (targets.get(to) ?? 0) + 1);

		let released = false;
		return {
			release: () => {
				if (released) return;
				released = true;
				const currentTargets = this.edges.get(from);
				const count = currentTargets?.get(to) ?? 0;
				if (count <= 1) currentTargets?.delete(to);
				else currentTargets?.set(to, count - 1);
				if (currentTargets?.size === 0) this.edges.delete(from);
			},
		};
	}

	clear(): void {
		this.edges.clear();
	}
}

export function deadlockMessage(cycle: string[]): string {
	return [
		`Deadlock prevented: ${cycle.join(" -> ")}.`,
		"Do not synchronously wait on an agent that is already waiting on you.",
		"Use wait=false, delegate in background, or return the question in the current task result.",
	].join(" ");
}

// ============================================================================
// Active runs (pi-agent-squad's active-runs.ts)
// ============================================================================


/**
 * A logical agent (for example, `actor`) may have more than one live run (a
 * background run and a synchronous run can coexist). Names are therefore not
 * run identities.
 *
 * This registry is deliberately in the parent's process. Children only know
 * their channel address; all routing decisions are made here, where the live
 * session handles are available.
 */
/** What routing needs of a running child: `subagent-host.ts`'s session handle. */
export interface RoutedSession {
	sendAndWait?: (message: string, timeoutMs: number, signal?: AbortSignal) => Promise<string>;
}

export interface ActiveRun {
	readonly runId: string;
	readonly agent: string;
	/** A unique address, e.g. actor#01ab23cd. */
	readonly address: string;
	readonly mode: "background" | "task";
	readonly readOnly: boolean;
	readonly cwd: string;
	readonly startedAt: number;
	readonly session?: Promise<RoutedSession>;
	readonly route: (msg: MessageRequest, signal?: AbortSignal) => Promise<string>;
}

export class ActiveRunRegistry {
	private readonly byAddress = new Map<string, ActiveRun>();
	private readonly byRunId = new Map<string, ActiveRun>();

	register(run: ActiveRun): void {
		const previousAddress = this.byAddress.get(run.address);
		if (previousAddress) this.remove(previousAddress);
		const previousRun = this.byRunId.get(run.runId);
		if (previousRun) this.remove(previousRun);
		this.byAddress.set(run.address, run);
		this.byRunId.set(run.runId, run);
	}

	remove(runOrId: ActiveRun | string): void {
		const run = typeof runOrId === "string" ? this.byRunId.get(runOrId) : runOrId;
		if (!run) return;
		if (this.byAddress.get(run.address) === run) this.byAddress.delete(run.address);
		if (this.byRunId.get(run.runId) === run) this.byRunId.delete(run.runId);
	}

	/**
	 * A logical name resolves to the newest live run, which makes `to=actor`
	 * useful when there is one active actor while still allowing
	 * `to=actor#…` (or a run id) to disambiguate parallel actors.
	 */
	resolve(target: string): ActiveRun | undefined {
		// Prefer the newest run for a logical name.
		let selected: ActiveRun | undefined;
		for (const run of this.byAddress.values()) {
			if (run.agent !== target) continue;
			if (!selected || run.startedAt > selected.startedAt) selected = run;
		}
		if (selected) return selected;
		return this.byAddress.get(target) ?? this.byRunId.get(target);
	}

	hasAddress(address: string): boolean {
		return this.byAddress.has(address);
	}

	resolveExact(addressOrRunId: string): ActiveRun | undefined {
		return this.byAddress.get(addressOrRunId) ?? this.byRunId.get(addressOrRunId);
	}

	/** Return the run that owns a sender channel. */
	findSender(msg: MessageRequest): ActiveRun | undefined {
		const run = this.byRunId.get(msg.fromRunId);
		if (run && run.address === msg.fromAgent) return run;
		return undefined;
	}

	list(): ActiveRun[] {
		return [...this.byAddress.values()].sort((a, b) => a.startedAt - b.startedAt);
	}

	clear(): void {
		this.byAddress.clear();
		this.byRunId.clear();
	}
}
