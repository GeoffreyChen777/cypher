/**
 * RegistryRoom — one Durable Object per per-user workspace registry
 * (`reg1/{orgId}/{userId}`), the wedge-proof replacement for the Loro
 * workspace doc (docs/design/registry-sync.md).
 *
 * The DO is the authority: it stores CURRENT row state in its SQLite (no
 * update log, no replay, no wasm), applies pushed ops with per-field LWW
 * (registry-core.ts), bumps one monotonic `seq` per accepted batch, and
 * broadcasts merged rows to every connected socket. Cold start is a table
 * read — the 2026-07/08 wedge class (CPU-limited history replay) cannot
 * exist here by construction.
 *
 * Persistence model:
 * - `rows` — the state. Written synchronously inside the message event (write
 *   rate is index-scale: renames, status flips — never transcript traffic).
 * - `meta` — seq counter, gcFloor, per-device push attribution, backup marks.
 * - `chat_wipes` — deleted chats whose cloud data is (to be) wiped
 *   (chat-wipes.ts). Survives tombstone GC and `/reset`.
 * - presence — memory-only by construction (15s client beats, rebroadcast).
 *
 * Hibernation discipline: ZERO wall-clock timers; ping/pong rides the
 * auto-response pair; the daily alarm does tombstone GC + the R2 backup, and
 * wipes deleted chats' cloud data once their grace period has passed
 * (chat-wipes.ts, docs/design/cloud-delete.md).
 */
import { ChatWipes } from "./chat-wipes";
import { applyOp, validateOp, type Op, type Row } from "./registry-core";
import { AUTH_USER_HEADER, type Env } from "../env";
import { Notifications } from "../notifications/notifications";

const DAY_MS = 24 * 60 * 60 * 1000;
/** Tombstones older than this are purged; cursors from before the purge
 * horizon get a full resync (`gcFloor`). */
const TOMBSTONE_RETAIN_MS = 30 * DAY_MS;
/** Ops per push batch — a cascade delete of a huge space stays comfortably
 * under this; anything larger is split by the client. */
const MAX_BATCH_OPS = 500;
/** Serialized inbound frame budget. */
const MAX_FRAME_BYTES = 1_000_000;

interface SocketState {
  userId: string;
  device: string;
  /** Set once a valid hello established the session. */
  ready?: boolean;
  /** The hello declared `caps: ["trust"]`: this client understands the
   * `trust` frame. Clients without it redial on an unknown frame type, so
   * they must never be sent one. */
  trust?: boolean;
}

/** Orphan-sweep reads (ops/orphan-sweep.ts); never forwarded by the Worker. */
export const SWEEP_CHATS_PATH = "/internal/chats";
export const SWEEP_BACKFILL_PATH = "/internal/backfill";

/** Hello capability: chain-head pushes (T1, docs/design/do-cost.md). */
const CAP_TRUST = "trust";

interface WireOp extends Op {}

interface PushOutcome {
  ok: number;
  rejected: number;
  lastOkAt: number;
}

export class RegistryRoom implements DurableObject {
  private readonly ctx: DurableObjectState;
  private readonly env: Env;
  /** device → last presence beat (epoch ms). Memory-only. */
  private readonly presence = new Map<string, number>();
  private readonly notifications: Notifications;
  private readonly wipes: ChatWipes;
  private alarmScheduling: Promise<void> = Promise.resolve();
  /** device → push attribution. Rebuilt from `meta:pushOutcomes` on first use,
   * accumulated in memory, flushed on socket close and on the alarm. No client
   * reads it; losing an unflushed delta to hibernation costs only precision. */
  private outcomes?: Map<string, PushOutcome>;
  private outcomesDirty = false;
  /** Mirror of `meta:backupDirty` (`undefined` = not yet read), so a batch
   * arriving at an already-dirty room does not rewrite the same flag. */
  private backupDirty?: boolean;
  /** The alarm instant this instance last set, `null` after an explicit
   * delete, `undefined` when unknown (fresh instance, or just after `alarm()`
   * ran — a direct call leaves the stored alarm in place, so re-read it).
   * `setAlarm` bills one row written and almost every call from a push path
   * re-sets the instant already scheduled. */
  private scheduledAlarm?: number | null;
  /** A TrustRoom subscription is in flight (one per instance at a time). */
  private trustSubscribing?: Promise<void>;

  constructor(ctx: DurableObjectState, env: Env) {
    this.ctx = ctx;
    this.env = env;
    ctx.storage.sql.exec(
      "CREATE TABLE IF NOT EXISTS rows (kind TEXT NOT NULL, id TEXT NOT NULL, seq INTEGER NOT NULL, deleted INTEGER NOT NULL, del_hlc TEXT, fields TEXT NOT NULL, clocks TEXT NOT NULL, PRIMARY KEY (kind, id))"
    );
    ctx.storage.sql.exec("CREATE INDEX IF NOT EXISTS rows_seq ON rows (seq)");
    ctx.storage.sql.exec(
      "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)"
    );
    this.notifications = new Notifications(ctx, env, (kind, id) => this.loadRow(kind, id), () => this.scheduleAlarm());
    this.wipes = new ChatWipes(ctx, env, {
      loadRow: (kind, id) => this.loadRow(kind, id),
      applyServerOps: (ops, userId) => this.applyServerOps(ops, userId),
      forgetChat: (chatId) => this.notifications.forgetChat(chatId),
      getMeta: (key) => this.getMeta(key),
      setMeta: (key, value) => this.setMeta(key, value)
    });
    // Same protocol-level keepalive as SessionRoom — and the same caveat: a
    // pong is runtime-answered and proves nothing about this DO's health.
    // Clients judge liveness by probe frames (crates/sync/src/registry.rs).
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  // ── meta helpers ──────────────────────────────────────────────────────────

  private getMeta(key: string): string | undefined {
    const rows = [...this.ctx.storage.sql.exec("SELECT value FROM meta WHERE key = ?", key)];
    return rows[0]?.value as string | undefined;
  }

  private setMeta(key: string, value: string): void {
    this.ctx.storage.sql.exec(
      "INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
      key,
      value
    );
  }

  private seq(): number {
    return Number(this.getMeta("seq") ?? "0");
  }

  private gcFloor(): number {
    return Number(this.getMeta("gcFloor") ?? "0");
  }

  // ── row storage ───────────────────────────────────────────────────────────

  private loadRow(kind: string, id: string): Row | undefined {
    const rows = [
      ...this.ctx.storage.sql.exec(
        "SELECT seq, deleted, del_hlc, fields, clocks FROM rows WHERE kind = ? AND id = ?",
        kind,
        id
      )
    ];
    const raw = rows[0];
    if (!raw) return undefined;
    return {
      kind,
      id,
      seq: raw.seq as number,
      deleted: (raw.deleted as number) === 1,
      ...(raw.del_hlc ? { delHlc: raw.del_hlc as string } : {}),
      fields: JSON.parse(raw.fields as string) as Row["fields"],
      clocks: JSON.parse(raw.clocks as string) as Row["clocks"]
    };
  }

  private saveRow(row: Row): void {
    this.ctx.storage.sql.exec(
      "INSERT INTO rows (kind, id, seq, deleted, del_hlc, fields, clocks) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(kind, id) DO UPDATE SET seq = excluded.seq, deleted = excluded.deleted, del_hlc = excluded.del_hlc, fields = excluded.fields, clocks = excluded.clocks",
      row.kind,
      row.id,
      row.seq,
      row.deleted ? 1 : 0,
      row.delHlc ?? null,
      JSON.stringify(row.fields),
      JSON.stringify(row.clocks)
    );
  }

  private rowsSince(cursor: number): Row[] {
    const out: Row[] = [];
    for (const raw of this.ctx.storage.sql.exec(
      "SELECT kind, id, seq, deleted, del_hlc, fields, clocks FROM rows WHERE seq > ? ORDER BY seq",
      cursor
    )) {
      out.push({
        kind: raw.kind as string,
        id: raw.id as string,
        seq: raw.seq as number,
        deleted: (raw.deleted as number) === 1,
        ...(raw.del_hlc ? { delHlc: raw.del_hlc as string } : {}),
        fields: JSON.parse(raw.fields as string) as Row["fields"],
        clocks: JSON.parse(raw.clocks as string) as Row["clocks"]
      });
    }
    return out;
  }

  // ── HTTP surface (only reachable through the authed Worker; org membership
  //    and the per-user room name were enforced there) ──────────────────────

  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    if (url.pathname === "/trust-head") return this.trustHead(request);
    if (url.pathname === SWEEP_CHATS_PATH || url.pathname === SWEEP_BACKFILL_PATH) return this.sweepRead(request, url);
    const userId = request.headers.get(AUTH_USER_HEADER);
    if (!userId) return json({ error: "unauthenticated" }, 401);
    // Chats deleted before deferred wipes shipped: queue them once.
    if (this.wipes.backfill(userId)) this.scheduleAlarm();
    if (url.pathname.startsWith("/notifications/")) {
      return this.notifications.fetch(request, url.pathname.slice("/notifications/".length));
    }

    if (url.pathname === "/ws") {
      const device = url.searchParams.get("device") ?? "";
      // The room's own name, for its TrustRoom subscription. Written once.
      const org = url.searchParams.get("org") ?? "";
      if (org !== "") {
        const self = `reg1/${org}/${userId}`;
        if (this.getMeta("self") !== self) this.setMeta("self", self);
      }
      const pair = new WebSocketPair();
      this.ctx.acceptWebSocket(pair[1]);
      const state: SocketState = { userId, device };
      pair[1].serializeAttachment(state);
      return new Response(null, { status: 101, webSocket: pair[0] });
    }

    if (url.pathname === "/stats" && request.method === "GET") {
      const rowCount = [...this.ctx.storage.sql.exec("SELECT COUNT(*) AS n FROM rows")][0]
        ?.n as number;
      const tombstones = [
        ...this.ctx.storage.sql.exec("SELECT COUNT(*) AS n FROM rows WHERE deleted = 1")
      ][0]?.n as number;
      return json({
        seq: this.seq(),
        gcFloor: this.gcFloor(),
        rowCount,
        tombstones,
        connectedSockets: this.ctx.getWebSockets().length,
        // The ONLY per-device attribution surface — kept from the 2026-08-05
        // incident tooling (SessionRoom's /stats pushOutcomes). Served from
        // memory: flushed table state plus this instance's unflushed delta.
        pushOutcomes: Object.fromEntries(this.loadOutcomes()) as Record<string, PushOutcome>,
        lastBackupSeq: Number(this.getMeta("backupSeq") ?? "0"),
        lastGcAt: Number(this.getMeta("lastGcAt") ?? "0"),
        chatWipes: this.wipes.stats()
      });
    }

    if (url.pathname === "/rows" && request.method === "GET") {
      // Pull over plain HTTPS. `since` follows the same full/delta decision
      // as the WebSocket hello; without it this remains the full repair read.
      const sinceRaw = url.searchParams.get("since");
      const sinceNumber = sinceRaw === null ? NaN : Number(sinceRaw);
      const cursor = Number.isInteger(sinceNumber) && sinceNumber >= 0 ? sinceNumber : null;
      const device = url.searchParams.get("device") ?? "";
      if (device !== "" && url.searchParams.get("beat") === "1") {
        const at = Date.now();
        this.presence.set(device, at);
        for (const socket of this.ctx.getWebSockets()) {
          const socketState = socket.deserializeAttachment() as SocketState | null;
          if (!socketState?.ready) continue;
          send(socket, { t: "presence", device, at });
        }
      }
      const seq = this.seq();
      const gcFloor = this.gcFloor();
      const full = cursor === null || cursor < gcFloor || cursor > seq;
      return json({
        seq,
        full,
        gcFloor,
        rows: full ? this.rowsSince(0) : this.rowsSince(cursor),
        presence: Object.fromEntries(this.presence)
      });
    }

    if (url.pathname === "/push" && request.method === "POST") {
      // The HTTPS push twin shares the exact validation and atomic apply path
      // with the WS protocol. LWW clocks make retries safe.
      const device = url.searchParams.get("device") ?? "";
      const declared = Number(request.headers.get("content-length") ?? "0");
      if (declared > 2 * 1024 * 1024) return json({ error: "too_large" }, 413);
      let frame: Record<string, unknown>;
      try {
        frame = (await request.json()) as Record<string, unknown>;
      } catch {
        return json({ error: "bad_push", message: "malformed body" }, 400);
      }
      const outcome = this.applyPushBatch(device, frame, userId);
      if (!outcome.ok) return json({ error: outcome.code, message: outcome.message }, 400);
      return json({ batch: outcome.batch, seq: outcome.seq, applied: outcome.applied });
    }

    if (url.pathname === "/reset" && request.method === "POST") {
      // Operator wipe. Recovery is automatic and lossless: every client
      // detects `state.seq < cursor` on its next hello and re-seeds the table
      // from its local rows with their ORIGINAL clocks (registry-core
      // rowToSeedOp) — the ws4 repair recipe, built in. `chat_wipes` stays:
      // re-seeded tombstones find their entries, so no wipe repeats.
      this.notifications.clearPending();
      this.ctx.storage.sql.exec("DELETE FROM rows");
      this.ctx.storage.sql.exec("DELETE FROM meta");
      // Memory mirrors of the meta rows just wiped.
      this.outcomes = new Map();
      this.outcomesDirty = false;
      this.backupDirty = false;
      this.scheduleAlarm();
      for (const ws of this.ctx.getWebSockets()) {
        try {
          ws.close(4410, "registry reset");
        } catch {
          /* already gone */
        }
      }
      return json({ ok: true });
    }

    return json({ error: "not found" }, 404);
  }

  // ── WebSocket protocol ────────────────────────────────────────────────────

  async webSocketMessage(ws: WebSocket, message: ArrayBuffer | string): Promise<void> {
    if (typeof message !== "string") {
      ws.close(1003, "text frames only");
      return;
    }
    if (message.length > MAX_FRAME_BYTES) {
      ws.close(1009, "frame too large");
      return;
    }
    let frame: Record<string, unknown>;
    try {
      frame = JSON.parse(message) as Record<string, unknown>;
    } catch {
      ws.close(1002, "bad json");
      return;
    }
    const state = ws.deserializeAttachment() as SocketState;
    switch (frame.t) {
      case "hello":
        this.handleHello(ws, state, frame);
        return;
      case "push":
        this.handlePush(ws, state, frame);
        return;
      case "presence":
        this.handlePresence(ws, state, frame);
        return;
      case "probe":
        send(ws, { t: "probe-ok", seq: this.seq() });
        return;
      default:
        send(ws, { t: "error", code: "bad_frame", message: `unknown frame: ${String(frame.t)}` });
    }
  }

  async webSocketClose(): Promise<void> {
    // Rows are written synchronously on push; only the attribution counters
    // are buffered, and this is their convergence point.
    this.flushOutcomes();
  }

  async webSocketError(): Promise<void> {
    this.flushOutcomes();
  }

  private handleHello(ws: WebSocket, state: SocketState, frame: Record<string, unknown>): void {
    const cursor = typeof frame.cursor === "number" && frame.cursor >= 0 ? frame.cursor : null;
    if (typeof frame.device === "string" && frame.device.length > 0) {
      state.device = frame.device;
    }
    state.ready = true;
    state.trust = Array.isArray(frame.caps) && frame.caps.includes(CAP_TRUST);
    ws.serializeAttachment(state);
    const trustLength = state.trust ? this.trustLength() : undefined;
    if (state.trust && trustLength === undefined) this.subscribeTrust(state.userId);
    const seq = this.seq();
    const gcFloor = this.gcFloor();
    // A cursor from before the tombstone-GC horizon may have missed purged
    // deletes; a cursor AHEAD of the server means the server lost state (a
    // reset/wipe) — both force `full`, and the client reacts by replacing
    // (former) or re-seeding the server (latter; see registry.rs).
    const full = cursor === null || cursor < gcFloor || cursor > seq;
    const rows = full ? this.rowsSince(0) : this.rowsSince(cursor);
    send(ws, {
      t: "state",
      seq,
      full,
      gcFloor,
      rows,
      presence: Object.fromEntries(this.presence),
      ...(trustLength === undefined ? {} : { trust: { length: trustLength } })
    });
  }

  // ── trust chain head (T1) ─────────────────────────────────────────────────

  private trustLength(): number | undefined {
    const raw = this.getMeta("trustLength");
    return raw === undefined ? undefined : Number(raw);
  }

  /** Store a chain length and tell every capable ready socket. Lengths only
   * grow, so a late retry carrying an older length is dropped. */
  private applyTrustLength(length: number): void {
    const known = this.trustLength();
    if (known !== undefined && length <= known) return;
    this.setMeta("trustLength", String(length));
    for (const socket of this.ctx.getWebSockets()) {
      const socketState = socket.deserializeAttachment() as SocketState | null;
      if (!socketState?.ready || !socketState.trust) continue;
      send(socket, { t: "trust", length });
    }
  }

  /** Subscribe at the user's TrustRoom and learn the current length. Once per
   * room (the length then stays in `meta`), again after `/reset`. */
  private subscribeTrust(userId: string): void {
    const trustRooms = this.env.TRUST_ROOMS;
    const self = this.getMeta("self");
    if (!trustRooms || !self || this.trustSubscribing) return;
    const run = async () => {
      try {
        const response = await trustRooms
          .get(trustRooms.idFromName(`t1/${userId}`))
          .fetch(`https://trust/head?subscribe=${encodeURIComponent(self)}`);
        if (!response.ok) return;
        const body = (await response.json()) as { length?: unknown };
        if (typeof body.length === "number" && Number.isInteger(body.length) && body.length >= 0) {
          this.applyTrustLength(body.length);
        }
      } catch {
        /* the next capable hello retries; clients keep polling meanwhile */
      } finally {
        this.trustSubscribing = undefined;
      }
    };
    this.trustSubscribing = run();
    this.ctx.waitUntil(this.trustSubscribing);
  }

  /** `POST /trust-head {length}` from the user's TrustRoom. Room-to-room
   * only: the Worker stamps the user header on everything it forwards, so a
   * request carrying it came from a client and is refused. */
  private async trustHead(request: Request): Promise<Response> {
    if (request.headers.get(AUTH_USER_HEADER)) return json({ error: "not found" }, 404);
    if (request.method !== "POST") return json({ error: "method not allowed" }, 405);
    let length: unknown;
    try {
      length = ((await request.json()) as { length?: unknown }).length;
    } catch {
      length = undefined;
    }
    if (typeof length !== "number" || !Number.isInteger(length) || length < 0) {
      return json({ error: "bad_length" }, 400);
    }
    this.applyTrustLength(length);
    return json({ ok: true });
  }

  /** The orphan sweep's view of this room (ops/orphan-sweep.ts). Worker-
   * internal like `/trust-head`: a request with the user header came from a
   * client and is refused.
   *
   * - `GET /internal/chats`: live and tombstoned `chats` ids and every
   *   `chat_wipes` state. Read-only.
   * - `POST /internal/backfill {userId}`: queue the deferred wipe of every
   *   tombstone that has no entry yet — what this room's next authed request
   *   would do anyway (`ChatWipes.backfill`), for users who never return. */
  private async sweepRead(request: Request, url: URL): Promise<Response> {
    if (request.headers.get(AUTH_USER_HEADER)) return json({ error: "not found" }, 404);
    if (url.pathname === SWEEP_CHATS_PATH) {
      if (request.method !== "GET") return json({ error: "method not allowed" }, 405);
      const live: string[] = [];
      const deleted: string[] = [];
      for (const raw of this.ctx.storage.sql.exec("SELECT id, deleted FROM rows WHERE kind = 'chats'")) {
        ((raw.deleted as number) === 1 ? deleted : live).push(raw.id as string);
      }
      const rowCount = [...this.ctx.storage.sql.exec("SELECT COUNT(*) AS n FROM rows")][0]?.n as number;
      return json({
        seq: this.seq(), rowCount, live, deleted, wipes: this.wipes.states(),
        backfilled: this.getMeta("chatWipeBackfill") === "1"
      });
    }
    if (request.method !== "POST") return json({ error: "method not allowed" }, 405);
    let userId: unknown;
    try {
      userId = ((await request.json()) as { userId?: unknown }).userId;
    } catch {
      userId = undefined;
    }
    if (typeof userId !== "string" || userId === "") return json({ error: "bad_user" }, 400);
    const queued = this.wipes.backfill(userId);
    if (queued) this.scheduleAlarm();
    await this.alarmScheduling;
    return json({ queued });
  }

  private handlePush(ws: WebSocket, state: SocketState, frame: Record<string, unknown>): void {
    const batch = typeof frame.batch === "string" ? frame.batch : "";
    if (!state.ready || batch === "" || !Array.isArray(frame.ops)) {
      this.recordPush(state.device, false);
      send(ws, { t: "error", code: "bad_push", message: "hello first / malformed push" });
      return;
    }
    const outcome = this.applyPushBatch(state.device, frame, state.userId);
    if (!outcome.ok) {
      send(ws, { t: "error", code: outcome.code, message: outcome.message });
      return;
    }
    send(ws, { t: "ack", batch: outcome.batch, seq: outcome.seq, applied: outcome.applied });
  }

  /** Validate, apply, broadcast, and return the result for either WS or HTTP. */
  private applyPushBatch(
    device: string,
    frame: Record<string, unknown>,
    userId: string
  ):
    | { ok: false; code: string; message: string }
    | { ok: true; batch: string; seq: number; applied: number } {
    const batch = typeof frame.batch === "string" ? frame.batch : "";
    if (batch === "" || !Array.isArray(frame.ops)) {
      this.recordPush(device, false);
      return { ok: false, code: "bad_push", message: "malformed push" };
    }
    const ops = frame.ops as WireOp[];
    if (ops.length === 0 || ops.length > MAX_BATCH_OPS) {
      this.recordPush(device, false);
      return { ok: false, code: "bad_push", message: `batch of ${ops.length} ops` };
    }
    for (const op of ops) {
      const invalid = validateOp(op);
      if (invalid) {
        // Reject the WHOLE batch: batches are transactional (cascade deletes)
        // and a client that builds one bad op is a client bug to surface, not
        // to partially apply. Rejections are attributed per device on /stats.
        this.recordPush(device, false);
        return { ok: false, code: "invalid_op", message: `${op.kind}/${op.id}: ${invalid}` };
      }
    }

    const { seq, applied } = this.applyOps(device, ops, userId);
    this.recordPush(device, true);
    return { ok: true, batch, seq, applied };
  }

  /** Ops the Edge writes itself (the deleted-parent child cascade,
   * chat-wipes.ts): the same apply path as a client batch, attributed to the
   * `edge` device. Invalid ops are dropped, never partially trusted. */
  private applyServerOps(ops: Op[], userId: string): void {
    const valid = ops.filter((op) => validateOp(op) === null);
    if (valid.length > 0) this.applyOps("edge", valid, userId);
  }

  /** Apply validated ops as one batch, broadcast, and return the seq. */
  private applyOps(device: string, ops: Op[], userId: string): { seq: number; applied: number } {
    // Apply atomically: DO events are single-threaded and SQLite writes in an
    // event commit together, so a mid-batch crash never persists half a batch.
    const nextSeq = this.seq() + 1;
    const touched = new Map<string, Row>();
    const originals = new Map<string, Row | undefined>();
    let applied = 0;
    for (const op of ops) {
      const key = `${op.kind}\u0000${op.id}`;
      const before = touched.get(key) ?? this.loadRow(op.kind, op.id);
      if (!originals.has(key)) originals.set(key, before);
      const { row, changed } = applyOp(before, op);
      if (!changed || row === undefined) continue;
      applied += 1;
      row.seq = nextSeq;
      touched.set(key, row);
    }
    if (applied > 0) {
      for (const row of touched.values()) this.saveRow(row);
      const changes = [...touched].map(([key, after]) => ({ before: originals.get(key), after }));
      this.notifications.observe(changes, device);
      this.wipes.observe(changes, userId);
      this.setMeta("seq", String(nextSeq));
      this.markBackupDirty();
    }
    const seq = applied > 0 ? nextSeq : this.seq();
    if (applied > 0) {
      // Merged full rows to EVERY ready socket (sender included — its op may
      // have lost LWW, and the merged row is the truth it must display).
      // Rows go out BEFORE the ack so the sender's authoritative state is
      // current by the time the ack retires its optimistic pending batch —
      // no between-frames flicker window.
      const rows = [...touched.values()];
      for (const socket of this.ctx.getWebSockets()) {
        const socketState = socket.deserializeAttachment() as SocketState | null;
        if (!socketState?.ready) continue;
        send(socket, { t: "rows", seq, rows });
      }
    }
    return { seq, applied };
  }

  private handlePresence(ws: WebSocket, state: SocketState, frame: Record<string, unknown>): void {
    if (!state.ready || state.device === "") return;
    const at = typeof frame.at === "number" ? frame.at : Date.now();
    this.presence.set(state.device, at);
    // Optional piggyback: the viewport's periodic activity refresh. This frame
    // already flows every 15s and bills 20:1, so carrying the refresh here
    // costs nothing, where the identical report over HTTP cost a full request.
    // Transitions still use HTTP because only they need the reply. A malformed
    // payload must not take the socket down — presence is liveness first.
    if (frame.activity && typeof frame.activity === "object") {
      try {
        this.notifications.applyActivity(frame.activity as Record<string, unknown>);
      } catch {
        /* ignore: an invalid refresh simply lets the lease lapse */
      }
    }
    for (const socket of this.ctx.getWebSockets()) {
      if (socket === ws) continue;
      const socketState = socket.deserializeAttachment() as SocketState | null;
      if (!socketState?.ready) continue;
      send(socket, { t: "presence", device: state.device, at });
    }
  }

  /** Rebuild the counters from the table once per instance (one read). */
  private loadOutcomes(): Map<string, PushOutcome> {
    if (!this.outcomes) {
      const stored = JSON.parse(this.getMeta("pushOutcomes") ?? "{}") as Record<string, PushOutcome>;
      this.outcomes = new Map(Object.entries(stored));
    }
    return this.outcomes;
  }

  private flushOutcomes(): void {
    if (!this.outcomesDirty || !this.outcomes) return;
    this.setMeta("pushOutcomes", JSON.stringify(Object.fromEntries(this.outcomes)));
    this.outcomesDirty = false;
  }

  private recordPush(device: string, ok: boolean): void {
    const key = device === "" ? "(unknown)" : device;
    const outcomes = this.loadOutcomes();
    const entry = outcomes.get(key) ?? { ok: 0, rejected: 0, lastOkAt: 0 };
    if (ok) {
      entry.ok += 1;
      entry.lastOkAt = Date.now();
    } else {
      entry.rejected += 1;
    }
    outcomes.set(key, entry);
    this.outcomesDirty = true;
  }

  private markBackupDirty(): void {
    if (this.backupDirty === undefined) {
      this.backupDirty = this.getMeta("backupDirty") === "1";
    }
    const alreadyDirty = this.backupDirty;
    if (!alreadyDirty) {
      this.setMeta("backupDirty", "1");
      this.backupDirty = true;
    }
    if (!Number(this.getMeta("backupDue") ?? "0")) {
      this.setMeta("backupDue", String(Date.now() + (alreadyDirty ? 0 : DAY_MS)));
    }
    this.scheduleAlarm();
  }

  private scheduleAlarm(): void {
    const schedule = async () => {
      // Pre-notification rooms have backupDirty but no backupDue. Persist a
      // deadline once; notification rescheduling must not move it forever.
      if (this.getMeta("backupDirty") === "1" && !Number(this.getMeta("backupDue") ?? "0")) {
        this.setMeta("backupDue", String(Date.now()));
      }
      const notificationDue = this.notifications.nextDue() ?? Infinity;
      const backupDue = this.getMeta("backupDirty") === "1"
        ? Number(this.getMeta("backupDue") ?? "0") : Infinity;
      const wipeDue = this.wipes.nextDue() ?? Infinity;
      const due = Math.min(notificationDue, backupDue, wipeDue);
      // Skip the write when the instant we want is already the one scheduled.
      // `getAlarm` is a read; `setAlarm`/`deleteAlarm` each bill a row written.
      if (this.scheduledAlarm === undefined) this.scheduledAlarm = await this.ctx.storage.getAlarm();
      if (Number.isFinite(due)) {
        // An overdue `due` still moves the clamped target every call, so this
        // only ever elides a genuinely redundant re-set.
        const target = Math.max(Date.now() + 1000, due);
        if (this.scheduledAlarm !== target) {
          await this.ctx.storage.setAlarm(target);
          this.scheduledAlarm = target;
        }
      } else if (this.scheduledAlarm !== null) {
        await this.ctx.storage.deleteAlarm();
        this.scheduledAlarm = null;
      }
    };
    this.alarmScheduling = this.alarmScheduling.then(schedule, schedule);
    this.ctx.waitUntil(this.alarmScheduling);
  }

  /** Daily alarm: tombstone GC + nightly R2 backup of the full table, and
   * any deleted-chat wipes that have come due. */
  async alarm(): Promise<void> {
    // The runtime clears a delivered alarm before invoking this, but a direct
    // call (tests, the tail of a previous alarm) does not — so drop to
    // "unknown" and let the next schedule re-read rather than assume null.
    this.scheduledAlarm = undefined;
    this.flushOutcomes();
    await this.notifications.flush();
    try {
      await this.wipes.run();
    } catch (err) {
      // Entries record their own failures; this only keeps an unexpected
      // throw from skipping the GC and backup below.
      console.error("registry: chat wipes failed", String(err));
    }
    if (this.getMeta("backupDirty") !== "1" || Number(this.getMeta("backupDue") ?? "0") > Date.now()) {
      this.scheduleAlarm();
      await this.alarmScheduling;
      return;
    }

    // 1. Tombstone GC. Raising gcFloor to the purged rows' max seq forces a
    //    full resync for any cursor that might have missed a purged delete.
    const horizon = Date.now() - TOMBSTONE_RETAIN_MS;
    const horizonHlc = `${String(horizon).padStart(13, "0")}-`;
    let purgedMaxSeq = 0;
    for (const raw of this.ctx.storage.sql.exec(
      "SELECT seq FROM rows WHERE deleted = 1 AND del_hlc < ?",
      horizonHlc
    )) {
      purgedMaxSeq = Math.max(purgedMaxSeq, raw.seq as number);
    }
    if (purgedMaxSeq > 0) {
      this.ctx.storage.sql.exec("DELETE FROM rows WHERE deleted = 1 AND del_hlc < ?", horizonHlc);
      this.setMeta("gcFloor", String(Math.max(this.gcFloor(), purgedMaxSeq)));
      this.setMeta("lastGcAt", String(Date.now()));
    }
    // Pending wipes live in their own table: purging a tombstone leaves its
    // entry, and an absent row counts as deleted when the wipe runs.
    this.wipes.gc(Date.now());

    // 2. Nightly R2 backup — monotonic by seq, so a wiped-and-reseeding room
    //    can never replace the last good copy with a hollow one.
    const seq = this.seq();
    if (seq > Number(this.getMeta("backupSeq") ?? "0")) {
      const rows = this.rowsSince(0);
      await this.env.BLOBS.put(
        `backup/registry/${this.ctx.id.toString()}/latest.json`,
        JSON.stringify({ seq, at: Date.now(), rows })
      );
      this.setMeta("backupSeq", String(seq));
    }
    if (this.seq() === seq) {
      this.setMeta("backupDirty", "0");
      this.setMeta("backupDue", "0");
      this.backupDirty = false;
    } else this.setMeta("backupDue", String(Date.now() + DAY_MS));
    this.scheduleAlarm();
    await this.alarmScheduling;
  }
}

const send = (ws: WebSocket, frame: Record<string, unknown>): void => {
  try {
    ws.send(JSON.stringify(frame));
  } catch {
    /* socket already gone; hibernation API cleans it up */
  }
};

const json = (value: unknown, status = 200): Response =>
  new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" }
  });
