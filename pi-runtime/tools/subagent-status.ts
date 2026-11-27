/**
 * The Subagents inspector's live board: the `cypher.subagents.v1` snapshot
 * (docs/design/runtimes.md §6.4), published by the shared `subagent` tool on
 * both runtimes. Ported unchanged from pi-agent-squad 0.9.0's
 * `cypher-status.ts` (with the cypher-host patch's `childChatId`) when Pi's
 * subagents moved onto the shared tool (D5); only where the snapshot goes is
 * new: a `StatusSink` instead of Pi's `ctx.ui.setStatus`.
 *
 * - Pi: the Pi adapter's sink is `ctx.ui.setStatus("cypher.subagents.v1",
 *   text)` in RPC mode; the Pi harness parses it (`parse_subagent_status`) into
 *   `AgentEvent::SubagentStatus`.
 * - Claude: the driver's sink writes that `subagentStatus` event itself.
 *
 * Contract (mirrors Cypher's `parse_subagent_status`, which validates every
 * field strictly and DROPS THE WHOLE SNAPSHOT on any violation):
 * - key `cypher.subagents.v1`, value `JSON.stringify({version: 1, runs: […]})`;
 *   blank text is a CLEAR snapshot.
 * - per run: `runId` + `agent` + `mode` (`sync|async|message`) + `status`
 *   (`running|done|error`) + `startedAt`/`updatedAt` epoch millis are
 *   required; `toolCallId`, `model`, `task`, `progress`, `endedAt`,
 *   `childChatId` optional.
 * - bounds: ≤32 runs, task ≤500 chars, progress ≤8 lines / 4KiB, snapshot
 *   ≤64KiB, `childChatId` ≤256 chars.
 *
 * `updatedAt` doubles as the heartbeat: Cypher greys a run out as stale after
 * 45s of silence, so live runs are republished on a timer.
 *
 * The shape is pinned by `protocol/vectors/subagent-status-v1.json`, which the
 * Pi harness's parser and this publisher both run.
 */

export const CYPHER_SUBAGENT_STATUS_KEY = "cypher.subagents.v1";

const SNAPSHOT_VERSION = 1;
/** Snapshot bounds — Cypher re-checks each one and ignores a snapshot that breaks any. */
const MAX_RUNS = 32;
const MAX_TASK_CHARS = 500;
const MAX_PROGRESS_LINES = 8;
const MAX_PROGRESS_BYTES = 4096;
const MAX_SNAPSHOT_BYTES = 64 * 1024;
/** Settled runs kept in the snapshot so the panel can show Done/Error instead of a row that vanishes. */
const MAX_TERMINAL_RUNS = 8;
/** Progress tail kept per run (Cypher renders the last line on the row). */
const MAX_PROGRESS_KEPT = 6;
const MAX_PROGRESS_LINE_CHARS = 160;
/** Republish period for live runs; Cypher's staleness window is 45s. */
const HEARTBEAT_MS = 10_000;
/**
 * Floor between progress-driven publishes. Every snapshot Cypher accepts is a
 * synced session-row write, and a busy child emits tool events several times a
 * second — lifecycle changes publish immediately, chatter coalesces.
 */
const MIN_PUBLISH_INTERVAL_MS = 750;

export type CypherRunMode = "sync" | "async" | "message";
export type CypherRunStatus = "running" | "done" | "error";

/** One run as published. Field names are the wire format — camelCase, epoch millis. */
export interface CypherRun {
	runId: string;
	toolCallId?: string;
	agent: string;
	model?: string;
	task: string;
	mode: CypherRunMode;
	status: CypherRunStatus;
	progress?: string;
	startedAt: number;
	updatedAt: number;
	endedAt?: number;
	/** The Cypher child chat hosting this run (the inspector opens it). */
	childChatId?: string;
}

export interface CypherStatusSnapshot {
	version: number;
	runs: CypherRun[];
}

export interface StartRunInput {
	runId: string;
	agent: string;
	task: string;
	mode: CypherRunMode;
	/** The parent tool call this run answers to (sync/async); absent for message activity. */
	toolCallId?: string;
	model?: string;
	startedAt?: number;
}

/** Where a snapshot goes: its text, or `undefined` to clear the board. */
export type StatusSink = (text: string | undefined) => void;

/**
 * The Claude driver's form of a snapshot: the `AgentEvent::SubagentStatus` the Pi harness makes
 * of Pi's status frame (`parse_subagent_status`), so the engine mirrors both runtimes' boards the
 * same way.
 */
export function subagentStatusEvent(text: string | undefined): { type: "subagentStatus"; runs: CypherRun[] } {
	return { type: "subagentStatus", runs: text ? (JSON.parse(text) as CypherStatusSnapshot).runs : [] };
}

/** Pi's sink: `ctx.ui.setStatus` in RPC mode only (a TUI keeps its own widget and is never handed this JSON). */
export function piStatusSink(ctx: { mode?: string; ui?: { setStatus?: (key: string, text: string | undefined) => void } } | undefined): StatusSink | undefined {
	const ui = ctx?.mode === "rpc" ? ctx.ui : undefined;
	return typeof ui?.setStatus === "function" ? (text) => ui.setStatus!(CYPHER_SUBAGENT_STATUS_KEY, text) : undefined;
}

function boundText(value: string, maxChars: number): string {
	const text = String(value ?? "").replace(/\s+/g, " ").trim();
	if (text.length <= maxChars) return text;
	// Cut on a code point boundary: Cypher counts characters, not UTF-16 units.
	return `${[...text].slice(0, Math.max(0, maxChars - 1)).join("")}…`;
}

function boundLine(value: string): string {
	const stripped = String(value ?? "").replace(/\u001b\[[0-9;]*[A-Za-z]/g, "");
	return boundText(stripped, MAX_PROGRESS_LINE_CHARS);
}

/** Join the kept tail within BOTH Cypher's line and byte caps. */
function renderProgress(lines: string[]): string | undefined {
	let kept = lines.filter((line) => line.length > 0).slice(-MAX_PROGRESS_LINES);
	while (kept.length > 0 && Buffer.byteLength(kept.join("\n"), "utf8") > MAX_PROGRESS_BYTES) {
		kept = kept.slice(1);
	}
	const text = kept.join("\n");
	return text.length > 0 ? text : undefined;
}

/** A short, human-readable argument for a child tool call ("bash: cargo test"). */
function summarizeToolArgs(args: unknown): string {
	if (!args || typeof args !== "object") return "";
	const record = args as Record<string, unknown>;
	for (const key of ["command", "path", "file_path", "pattern", "query", "url"]) {
		const value = record[key];
		if (typeof value === "string" && value.trim()) return boundText(value, 60);
	}
	return "";
}

/** First meaningful line of an assistant message's text content. */
function assistantHeadline(message: any): string {
	const content = message?.content;
	const parts = Array.isArray(content) ? content : [];
	for (const part of parts) {
		const text = typeof part?.text === "string" ? part.text : "";
		const line = text.split("\n").map((l: string) => l.trim()).find((l: string) => l.length > 0);
		if (line) return boundLine(line);
	}
	if (typeof content === "string") {
		const line = content.split("\n").map((l) => l.trim()).find((l) => l.length > 0);
		if (line) return boundLine(line);
	}
	return "";
}

/**
 * The live run ledger Cypher reads. Deliberately independent of the TUI
 * widget: the widget is presentation for a terminal, this is a protocol.
 */
export class CypherStatusPublisher {
	private runs = new Map<string, CypherRun>();
	private progress = new Map<string, string[]>();
	private ui: StatusSink | undefined;
	private timer: ReturnType<typeof setInterval> | undefined;
	private pending: ReturnType<typeof setTimeout> | undefined;
	private lastPublishAt = 0;
	/** Last published text — an unchanged snapshot is never re-sent. */
	private lastPublished: string | undefined;

	/** Where snapshots go from now on (none: nothing is published). Re-attaching (a new session) keeps whatever is live. */
	attach(sink: StatusSink | undefined): void {
		this.ui = sink;
		this.lastPublished = undefined;
		if (!this.ui) {
			this.stopHeartbeat();
			return;
		}
		if (this.liveCount() > 0) this.startHeartbeat();
		this.publish(true);
	}

	/** Session shutdown: clear the board so Cypher never keeps a ghost runner. */
	shutdown(): void {
		this.runs.clear();
		this.progress.clear();
		this.stopHeartbeat();
		this.cancelPending();
		if (this.ui) {
			this.ui(undefined);
			this.lastPublished = undefined;
		}
		this.ui = undefined;
	}

	get size(): number {
		return this.runs.size;
	}

	/** Is this run still published as running? */
	isLive(runId: string): boolean {
		return this.runs.get(runId)?.status === "running";
	}

	/** Snapshot the publisher would send right now (the unit-test surface). */
	snapshot(): CypherStatusSnapshot {
		return { version: SNAPSHOT_VERSION, runs: this.orderedRuns() };
	}

	start(input: StartRunInput): void {
		const now = Date.now();
		const startedAt = input.startedAt ?? now;
		this.runs.set(input.runId, {
			runId: input.runId,
			...(input.toolCallId ? { toolCallId: input.toolCallId } : {}),
			agent: boundText(input.agent, 120) || "subagent",
			...(input.model ? { model: boundText(input.model, 120) } : {}),
			task: boundText(input.task, MAX_TASK_CHARS),
			mode: input.mode,
			status: "running",
			startedAt,
			updatedAt: now,
		});
		this.progress.delete(input.runId);
		this.startHeartbeat();
		this.publish(true);
	}

	/** Link a run to the Cypher child chat hosting it. */
	linkChild(runId: string, childChatId: string): void {
		const run = this.runs.get(runId);
		// Cypher drops a whole snapshot over an over-long id; never send one.
		if (!run || !childChatId || childChatId.length > 256 || run.childChatId === childChatId) return;
		run.childChatId = childChatId;
		run.updatedAt = Date.now();
		this.publish(true);
	}

	/** Model discovered mid-run, or a new progress line. No-op for unknown runs. */
	update(runId: string, patch: { model?: string; progressLine?: string }): void {
		const run = this.runs.get(runId);
		if (!run || run.status !== "running") return;
		let changed = false;
		if (patch.model && !run.model) {
			run.model = boundText(patch.model, 120);
			changed = true;
		}
		const line = patch.progressLine ? boundLine(patch.progressLine) : "";
		if (line) {
			const lines = this.progress.get(runId) ?? [];
			// Consecutive duplicates are noise (a tool retried on every chunk).
			if (lines[lines.length - 1] !== line) {
				lines.push(line);
				this.progress.set(runId, lines.slice(-MAX_PROGRESS_KEPT));
				changed = true;
			}
		}
		if (!changed) return;
		run.updatedAt = Date.now();
		this.publish();
	}

	/**
	 * Terminalize a run only if it is still live — a teardown path that can run
	 * after a specific `finish` (or after the owner lost interest) must never
	 * leave a runner published forever.
	 */
	settleIfLive(runId: string, status: Exclude<CypherRunStatus, "running">, detail?: string): void {
		if (!this.isLive(runId)) return;
		this.finish(runId, status, detail);
	}

	finish(runId: string, status: Exclude<CypherRunStatus, "running">, detail?: string): void {
		const run = this.runs.get(runId);
		if (!run) return;
		const now = Date.now();
		run.status = status;
		run.updatedAt = now;
		run.endedAt = now;
		const line = detail ? boundLine(detail) : "";
		if (line) {
			const lines = this.progress.get(runId) ?? [];
			lines.push(line);
			this.progress.set(runId, lines.slice(-MAX_PROGRESS_KEPT));
		}
		this.trimTerminal();
		if (this.liveCount() === 0) this.stopHeartbeat();
		this.publish(true);
	}

	/**
	 * The child chat's events (as `subagent-host.ts` re-emits them) → model + a
	 * progress tail. Best effort: the run is still reported without any of this.
	 */
	observeChildEvent(runId: string, event: any): void {
		if (!this.runs.has(runId)) return;
		// This runs inside the child's event dispatch, which does NOT guard its
		// callbacks: a throw here would break the run itself.
		try {
			const type = event?.type;
			if (type === "tool_execution_start") {
				const name = String(event?.toolName ?? "tool");
				const args = summarizeToolArgs(event?.args);
				this.update(runId, { progressLine: args ? `${name}: ${args}` : name });
				return;
			}
			if (type === "message_end" && event?.message?.role === "assistant") {
				const model = typeof event.message.model === "string" ? event.message.model : undefined;
				this.update(runId, { model, progressLine: assistantHeadline(event.message) });
			}
		} catch {
			/* a malformed child event is never worth a failed run */
		}
	}

	private liveCount(): number {
		let live = 0;
		for (const run of this.runs.values()) if (run.status === "running") live++;
		return live;
	}

	/** Live first (oldest first), then the most recently settled. */
	private orderedRuns(): CypherRun[] {
		const all = [...this.runs.values()];
		const live = all.filter((run) => run.status === "running").sort((a, b) => a.startedAt - b.startedAt);
		const settled = all
			.filter((run) => run.status !== "running")
			.sort((a, b) => (b.endedAt ?? b.updatedAt) - (a.endedAt ?? a.updatedAt));
		return [...live, ...settled].slice(0, MAX_RUNS).map((run) => {
			const progress = renderProgress(this.progress.get(run.runId) ?? []);
			return progress ? { ...run, progress } : { ...run };
		});
	}

	/** Keep the settled tail bounded so a long session never grows the board. */
	private trimTerminal(): void {
		const settled = [...this.runs.values()]
			.filter((run) => run.status !== "running")
			.sort((a, b) => (b.endedAt ?? b.updatedAt) - (a.endedAt ?? a.updatedAt));
		for (const run of settled.slice(MAX_TERMINAL_RUNS)) {
			this.runs.delete(run.runId);
			this.progress.delete(run.runId);
		}
	}

	private startHeartbeat(): void {
		// Nothing consumes the snapshot without a sink, so a run without one
		// must not even carry the timer.
		if (!this.ui || this.timer) return;
		this.timer = setInterval(() => {
			if (this.liveCount() === 0) {
				this.stopHeartbeat();
				return;
			}
			const now = Date.now();
			for (const run of this.runs.values()) if (run.status === "running") run.updatedAt = now;
			this.publish(true);
		}, HEARTBEAT_MS);
		// A heartbeat must never hold the process open.
		this.timer.unref?.();
	}

	private stopHeartbeat(): void {
		if (!this.timer) return;
		clearInterval(this.timer);
		this.timer = undefined;
	}

	/** `immediate` = a lifecycle change; anything else coalesces. */
	private publish(immediate = false): void {
		if (!this.ui) return;
		const waited = Date.now() - this.lastPublishAt;
		if (!immediate && waited < MIN_PUBLISH_INTERVAL_MS) {
			if (this.pending) return;
			this.pending = setTimeout(() => {
				this.pending = undefined;
				this.publishNow();
			}, MIN_PUBLISH_INTERVAL_MS - waited);
			this.pending.unref?.();
			return;
		}
		this.cancelPending();
		this.publishNow();
	}

	private publishNow(): void {
		if (!this.ui) return;
		const text = serializeSnapshot(this.orderedRuns());
		this.lastPublishAt = Date.now();
		if (text === this.lastPublished) return;
		this.lastPublished = text;
		try {
			this.ui(text);
		} catch {
			/* a status frame must never break a run */
		}
	}

	private cancelPending(): void {
		if (!this.pending) return;
		clearTimeout(this.pending);
		this.pending = undefined;
	}
}

/**
 * Serialize within the 64KiB cap. Over budget, progress goes first, then the
 * settled tail — the live runs are the part Cypher cannot re-derive.
 */
export function serializeSnapshot(runs: CypherRun[]): string {
	const encode = (list: CypherRun[]) => JSON.stringify({ version: SNAPSHOT_VERSION, runs: list });
	let text = encode(runs);
	if (Buffer.byteLength(text, "utf8") <= MAX_SNAPSHOT_BYTES) return text;
	const withoutProgress = runs.map(({ progress: _progress, ...run }) => run as CypherRun);
	text = encode(withoutProgress);
	if (Buffer.byteLength(text, "utf8") <= MAX_SNAPSHOT_BYTES) return text;
	let live = withoutProgress.filter((run) => run.status === "running");
	text = encode(live);
	while (live.length > 1 && Buffer.byteLength(text, "utf8") > MAX_SNAPSHOT_BYTES) {
		live = live.slice(0, Math.floor(live.length / 2));
		text = encode(live);
	}
	return text;
}
