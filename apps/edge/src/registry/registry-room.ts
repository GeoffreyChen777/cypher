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
 * - `device_seen` — each device's last hello and its caps
 *   (docs/design/e2e-chats.md §8.2), at most one write per device per hour
 *   unless its caps changed. Served as `state.clients` to `e2e1` hellos only.
 * - presence — memory-only by construction (15s client beats, rebroadcast).
 *
 * Hibernation discipline: ZERO wall-clock timers; ping/pong rides the
 * auto-response pair; the daily alarm does tombstone GC + the R2 backup, and
 * wipes deleted chats' cloud data once their grace period has passed
 * (chat-wipes.ts, docs/design/cloud-delete.md).
 */
import { ChatWipes } from "./chat-wipes";
import { applyOp, validateOp, type Op, type Row } from "./registry-core";
import { KEPT_ROOM_KINDS, roomDocIds } from "./room-owners";
import { AUTH_USER_HEADER, type Env } from "../env";
import { Notifications } from "../notifications/notifications";
import { MAX_NOTIFICATION_BODY_BYTES, type Activity } from "../notifications/notifications-model";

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
  /** The hello declared `caps: ["e2e1"]`: this client reads encrypted chats
   * and gets `state.clients` and the E2E head (`trust.e2e`). */
  e2e1?: boolean;
  /** The hello declared `caps: ["notify"]`: this client understands the
   * `notify` / `notified` request-reply pair (N2, docs/design/do-cost.md). */
  notify?: boolean;
  /** The hello declared `caps: ["conn_presence"]`: this client derives peer
   * liveness from live WebSockets + `presence_gone` / `presence_mode` (W3-5).
   * Clients without it redial on unknown `t`, so they must never receive
   * `presence_gone` or `presence_mode`. */
  connPresence?: boolean;
  /** Epoch ms when this socket completed `hello` (for hibernation presence reconstruction). */
  connectedAt?: number;
  /** Normalized ephemeral viewport activity for W3-1 (survives hibernation with 0 SQLite writes). */
  activity?: Activity;
  /** Bounded recent foreground chat targets for W3-1 across hibernation. */
  activityTargets?: { chatId: string; at: number }[];
}

/** The E2E head the user's TrustRoom pushes with its chain length
 * (trust/trust-e2e.ts `E2eHead`). */
interface E2eHead {
  keys: number;
  recoveryRev: number;
  policyRev: number;
  rev: number;
}

/** Orphan-sweep reads (ops/orphan-sweep.ts); never forwarded by the Worker. */
export const SWEEP_CHATS_PATH = "/internal/chats";
export const SWEEP_BACKFILL_PATH = "/internal/backfill";

/** Hello capability: chain-head pushes (T1, docs/design/do-cost.md). */
const CAP_TRUST = "trust";
/** Hello capability: end-to-end encrypted chats (docs/design/e2e-chats.md §8.2). */
const CAP_E2E1 = "e2e1";
/** Hello capability: notification reports over the registry socket (N2, docs/design/do-cost.md). */
const CAP_NOTIFY = "notify";
/** Hello capability: connection-derived presence (`presence_gone` / `presence_mode`, W3-5). */
const CAP_CONN_PRESENCE = "conn_presence";
/** Hello capability: oversized WS `state` handoff via `state_paged` + `GET /rows?paged=1`. */
const CAP_PAGED_SYNC = "paged_sync";
/** Estimated serialized rows size above which a `paged_sync`-capable hello hands off to HTTPS pagination. */
const WS_STATE_PAGED_THRESHOLD_BYTES = 512 * 1024;
/** `GET /rows?paged=1` byte/row budget defaults and clamps. */
const DEFAULT_PAGE_BYTES = 1_048_576;
const MIN_PAGE_BYTES = 64 * 1024;
const MAX_PAGE_BYTES = 4 * 1024 * 1024;
const DEFAULT_PAGE_ROWS = 1000;
const MIN_PAGE_ROWS = 1;
const MAX_PAGE_ROWS = 5000;
const TEXT_ENCODER = new TextEncoder();
/** `device_seen`: a device's row is rewritten at most this often (its caps
 * changing writes at once), kept this long, and listed this many at most. */
const SEEN_WRITE_MS = 60 * 60 * 1000;
const SEEN_RETAIN_MS = 90 * DAY_MS;
const SEEN_LIST_MAX = 64;
const SEEN_TABLE_MAX = 1024;
const DEVICE_RE = /^[A-Za-z0-9_-]{1,128}$/;
const CAP_RE = /^[a-z0-9][a-z0-9._-]{0,31}$/;
const MAX_CAPS = 16;

/** A hello's caps as stored: known-shaped strings, deduplicated, bounded. */
export const helloCaps = (raw: unknown): string[] => {
  if (!Array.isArray(raw)) return [];
  const caps: string[] = [];
  for (const value of raw) {
    if (typeof value === "string" && CAP_RE.test(value) && !caps.includes(value)) caps.push(value);
    if (caps.length === MAX_CAPS) break;
  }
  return caps;
};

const e2eHeadOf = (value: unknown): E2eHead | undefined => {
  if (typeof value !== "object" || value === null) return undefined;
  const head = value as Record<string, unknown>;
  const count = (n: unknown) => typeof n === "number" && Number.isSafeInteger(n) && n >= 0;
  if (!count(head.keys) || !count(head.recoveryRev) || !count(head.policyRev) || !count(head.rev)) return undefined;
  return { keys: head.keys as number, recoveryRev: head.recoveryRev as number, policyRev: head.policyRev as number, rev: head.rev as number };
};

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
  /** Mirror of the monotonic `seq` counter (`undefined` = not yet seeded).
   * Seeded lazily from `max(MAX(rows.seq), meta.seq, gcFloor)` so pushes incur
   * 0 `meta:seq` writes; persisted only on `/reset` and tombstone GC (W3-2). */
  private currentSeq?: number;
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
  /** device → the `device_seen` row as last read or written. Memory-only. */
  private readonly seen = new Map<string, { at: number; caps: string }>();
  /** Last `legacyPeers` value sent to each `conn_presence` socket (W3-5). */
  private readonly lastLegacyPeers = new WeakMap<WebSocket, boolean>();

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
    ctx.storage.sql.exec(
      "CREATE TABLE IF NOT EXISTS device_seen (device TEXT PRIMARY KEY, at INTEGER NOT NULL, caps TEXT NOT NULL)"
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
    if (this.currentSeq === undefined) {
      const maxRowSeq = Number(
        [...this.ctx.storage.sql.exec("SELECT COALESCE(MAX(seq), 0) AS m FROM rows")][0]?.m ?? 0
      );
      const metaSeq = Number(this.getMeta("seq") ?? "0");
      this.currentSeq = Math.max(maxRowSeq, metaSeq, this.gcFloor());
    }
    return this.currentSeq;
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

  private parseRow(raw: Record<string, SqlStorageValue>): Row {
    return {
      kind: raw.kind as string,
      id: raw.id as string,
      seq: raw.seq as number,
      deleted: (raw.deleted as number) === 1,
      ...(raw.del_hlc ? { delHlc: raw.del_hlc as string } : {}),
      fields: JSON.parse(raw.fields as string) as Row["fields"],
      clocks: JSON.parse(raw.clocks as string) as Row["clocks"]
    };
  }

  private rowsSince(cursor: number): Row[] {
    const out: Row[] = [];
    for (const raw of this.ctx.storage.sql.exec(
      "SELECT kind, id, seq, deleted, del_hlc, fields, clocks FROM rows WHERE seq > ? ORDER BY seq",
      cursor
    )) {
      out.push(this.parseRow(raw));
    }
    return out;
  }

  /** Lightweight SQLite byte estimate for pending hello `rows` so an oversized
   * snapshot triggers `state_paged` without materializing 10+ MiB in JS. */
  private estimateRowsBytes(cursor: number | null): number {
    const row =
      cursor === null
        ? [
            ...this.ctx.storage.sql.exec(
              "SELECT COALESCE(SUM(length(CAST(kind AS BLOB)) + length(CAST(id AS BLOB)) + length(CAST(fields AS BLOB)) + length(CAST(clocks AS BLOB)) + 128), 0) AS bytes FROM rows"
            )
          ][0]
        : [
            ...this.ctx.storage.sql.exec(
              "SELECT COALESCE(SUM(length(CAST(kind AS BLOB)) + length(CAST(id AS BLOB)) + length(CAST(fields AS BLOB)) + length(CAST(clocks AS BLOB)) + 128), 0) AS bytes FROM rows WHERE seq > ?",
              cursor
            )
          ][0];
    return Number(row?.bytes ?? 0);
  }

  /** Keyset-paginated full scan ordered by primary key `(kind, id)`. Always
   * emits at least 1 row when any remain so an oversized single row can never
   * deadlock pagination. */
  private rowsFullPage(
    afterKind: string | null,
    afterId: string | null,
    maxBytes: number,
    maxRows: number
  ): { rows: Row[]; hasMore: boolean; nextAfterKind?: string; nextAfterId?: string } {
    const cursor =
      afterKind !== null
        ? this.ctx.storage.sql.exec(
            "SELECT kind, id, seq, deleted, del_hlc, fields, clocks FROM rows WHERE (kind > ? OR (kind = ? AND id > ?)) ORDER BY kind, id LIMIT ?",
            afterKind,
            afterKind,
            afterId ?? "",
            maxRows + 1
          )
        : this.ctx.storage.sql.exec(
            "SELECT kind, id, seq, deleted, del_hlc, fields, clocks FROM rows ORDER BY kind, id LIMIT ?",
            maxRows + 1
          );
    const rows: Row[] = [];
    let usedBytes = 0;
    let hasMore = false;
    for (const raw of cursor) {
      if (rows.length >= maxRows) {
        hasMore = true;
        break;
      }
      const row = this.parseRow(raw);
      const rowBytes = TEXT_ENCODER.encode(JSON.stringify(row)).byteLength + 1;
      if (rows.length > 0 && usedBytes + rowBytes > maxBytes) {
        hasMore = true;
        break;
      }
      rows.push(row);
      usedBytes += rowBytes;
    }
    if (hasMore && rows.length > 0) {
      const last = rows[rows.length - 1]!;
      return { rows, hasMore: true, nextAfterKind: last.kind, nextAfterId: last.id };
    }
    return { rows, hasMore: false };
  }

  /** `seq`-boundary-paginated delta scan (`WHERE seq > cursor ORDER BY seq, kind, id`).
   * Never splits rows sharing the same `seq` across pages, and always emits at
   * least one complete `seq` batch when any remain. */
  private rowsDeltaPage(
    cursor: number,
    maxBytes: number,
    maxRows: number
  ): { rows: Row[]; hasMore: boolean; lastEmittedSeq: number } {
    const sqlCursor = this.ctx.storage.sql.exec(
      "SELECT kind, id, seq, deleted, del_hlc, fields, clocks FROM rows WHERE seq > ? ORDER BY seq, kind, id",
      cursor
    );
    const rows: Row[] = [];
    let usedBytes = 0;
    let lastEmittedSeq = cursor;
    let hasMore = false;

    let batchSeq: number | null = null;
    let batchRows: Row[] = [];
    let batchBytes = 0;

    const flushBatch = (): void => {
      if (batchRows.length === 0 || batchSeq === null) return;
      rows.push(...batchRows);
      usedBytes += batchBytes;
      lastEmittedSeq = batchSeq;
      batchRows = [];
      batchBytes = 0;
    };

    for (const raw of sqlCursor) {
      const row = this.parseRow(raw);
      const rowBytes = TEXT_ENCODER.encode(JSON.stringify(row)).byteLength + 1;
      if (batchSeq !== null && row.seq !== batchSeq) {
        flushBatch();
        batchSeq = row.seq;
        if (rows.length > 0 && (rows.length + 1 > maxRows || usedBytes + rowBytes > maxBytes)) {
          hasMore = true;
          break;
        }
        batchRows.push(row);
        batchBytes = rowBytes;
        continue;
      }
      batchSeq = row.seq;
      if (
        rows.length > 0 &&
        (rows.length + batchRows.length + 1 > maxRows || usedBytes + batchBytes + rowBytes > maxBytes)
      ) {
        batchRows = [];
        batchBytes = 0;
        hasMore = true;
        break;
      }
      batchRows.push(row);
      batchBytes += rowBytes;
    }

    if (!hasMore) {
      flushBatch();
    }
    return { rows, hasMore, lastEmittedSeq };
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
      const presence = this.presenceSnapshot(Date.now());
      if (url.searchParams.get("paged") !== "1") {
        return json({
          seq,
          full,
          gcFloor,
          rows: full ? this.rowsSince(0) : this.rowsSince(cursor),
          presence
        });
      }
      const maxBytes = clampParam(
        url.searchParams.get("maxBytes"),
        DEFAULT_PAGE_BYTES,
        MIN_PAGE_BYTES,
        MAX_PAGE_BYTES
      );
      const maxRows = clampParam(
        url.searchParams.get("maxRows"),
        DEFAULT_PAGE_ROWS,
        MIN_PAGE_ROWS,
        MAX_PAGE_ROWS
      );
      if (full) {
        const afterKind = url.searchParams.get("afterKind");
        const afterId = url.searchParams.get("afterId");
        const page = this.rowsFullPage(afterKind, afterId, maxBytes, maxRows);
        return json({
          seq,
          full: true,
          gcFloor,
          rows: page.rows,
          presence,
          hasMore: page.hasMore,
          ...(page.hasMore
            ? { nextAfterKind: page.nextAfterKind, nextAfterId: page.nextAfterId }
            : {})
        });
      }
      const page = this.rowsDeltaPage(cursor, maxBytes, maxRows);
      return json({
        seq: page.hasMore ? page.lastEmittedSeq : seq,
        full: false,
        gcFloor,
        rows: page.rows,
        presence,
        hasMore: page.hasMore,
        ...(page.hasMore ? { nextSince: page.lastEmittedSeq } : {})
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
      this.setMeta("seq", "0");
      // Memory mirrors of the meta rows just wiped.
      this.currentSeq = 0;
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
      case "notify":
        this.handleNotify(ws, state, frame);
        return;
      case "probe":
        send(ws, { t: "probe-ok", seq: this.seq() });
        return;
      default:
        send(ws, { t: "error", code: "bad_frame", message: `unknown frame: ${String(frame.t)}` });
    }
  }

  async webSocketClose(ws: WebSocket): Promise<void> {
    this.handleSocketDisconnect(ws);
  }

  async webSocketError(ws: WebSocket): Promise<void> {
    this.handleSocketDisconnect(ws);
  }

  /** Merge in-memory `this.presence` with live ready sockets from
   * `ctx.getWebSockets()` attachments so connected `conn_presence` devices
   * appear online even across DO hibernation (W3-5). */
  private presenceSnapshot(now: number): Record<string, number> {
    const merged: Record<string, number> = Object.fromEntries(this.presence);
    for (const socket of this.ctx.getWebSockets()) {
      const socketState = socket.deserializeAttachment() as SocketState | null;
      if (!socketState?.ready || socketState.device === "") continue;
      if (socketState.connPresence) {
        merged[socketState.device] = Math.max(merged[socketState.device] ?? 0, now);
      } else if (socketState.connectedAt !== undefined) {
        merged[socketState.device] = Math.max(merged[socketState.device] ?? 0, socketState.connectedAt);
      }
    }
    return merged;
  }

  /** True iff any OTHER ready socket (on a different device when `forState.device`
   * is non-empty) does not have `connPresence === true` (W3-5). */
  private hasLegacyPeers(forWs: WebSocket, forState: SocketState, excludeWs?: WebSocket): boolean {
    for (const other of this.ctx.getWebSockets()) {
      if (other === forWs || other === excludeWs) continue;
      const otherState = other.deserializeAttachment() as SocketState | null;
      if (!otherState?.ready) continue;
      if (forState.device !== "" && otherState.device === forState.device) continue;
      if (!otherState.connPresence) return true;
    }
    return false;
  }

  private handleSocketDisconnect(ws: WebSocket): void {
    // Rows are written synchronously on push; only the attribution counters
    // are buffered, and this is their convergence point.
    this.flushOutcomes();
    this.lastLegacyPeers.delete(ws);
    const state = ws.deserializeAttachment() as SocketState | null;
    if (!state?.ready) return;
    const remaining = this.ctx.getWebSockets().filter((other) => other !== ws);
    const deviceStillConnected =
      state.device !== "" &&
      remaining.some((other) => {
        const otherState = other.deserializeAttachment() as SocketState | null;
        return Boolean(otherState?.ready && otherState.device === state.device);
      });
    const now = Date.now();
    if (state.device !== "" && !deviceStillConnected) {
      this.presence.delete(state.device);
      // NEVER send `presence_gone` to legacy sockets without `conn_presence`.
      for (const other of remaining) {
        const otherState = other.deserializeAttachment() as SocketState | null;
        if (!otherState?.ready || !otherState.connPresence) continue;
        send(other, { t: "presence_gone", device: state.device, at: now });
      }
    }
    for (const other of remaining) {
      const otherState = other.deserializeAttachment() as SocketState | null;
      if (!otherState?.ready || !otherState.connPresence) continue;
      const nextLegacy = this.hasLegacyPeers(other, otherState, ws);
      const prevLegacy = this.lastLegacyPeers.get(other);
      if (prevLegacy === undefined || prevLegacy !== nextLegacy) {
        this.lastLegacyPeers.set(other, nextLegacy);
        send(other, { t: "presence_mode", legacyPeers: nextLegacy });
      }
    }
  }

  private handleHello(ws: WebSocket, state: SocketState, frame: Record<string, unknown>): void {
    const now = Date.now();
    const cursor = typeof frame.cursor === "number" && frame.cursor >= 0 ? frame.cursor : null;
    if (typeof frame.device === "string" && frame.device.length > 0) {
      state.device = frame.device;
    }
    const caps = helloCaps(frame.caps);
    const seq = this.seq();
    const gcFloor = this.gcFloor();
    // A cursor from before the tombstone-GC horizon may have missed purged
    // deletes; a cursor AHEAD of the server means the server lost state (a
    // reset/wipe) — both force `full`, and the client reacts by replacing
    // (former) or re-seeding the server (latter; see registry.rs).
    const full = cursor === null || cursor < gcFloor || cursor > seq;
    // Capability-gated paged handoff: when the pending rows exceed the safe WS
    // threshold, answer with `state_paged` and leave `state.ready = false` so
    // the client pages over HTTPS (`GET /rows?paged=1`) and re-sends `hello` on
    // this same WebSocket for a tiny delta join. Legacy clients without
    // `paged_sync` keep the original single-frame `state` path unchanged.
    if (
      caps.includes(CAP_PAGED_SYNC) &&
      this.estimateRowsBytes(full ? null : cursor) > WS_STATE_PAGED_THRESHOLD_BYTES
    ) {
      state.ready = false;
      ws.serializeAttachment(state);
      send(ws, { t: "state_paged", seq, full, gcFloor });
      return;
    }
    state.ready = true;
    state.trust = caps.includes(CAP_TRUST);
    state.e2e1 = caps.includes(CAP_E2E1);
    state.notify = caps.includes(CAP_NOTIFY);
    state.connPresence = caps.includes(CAP_CONN_PRESENCE);
    state.connectedAt = now;
    ws.serializeAttachment(state);
    if (state.device !== "") {
      this.presence.set(state.device, now);
    }
    this.recordSeen(state.device, caps);
    const trustLength = state.trust ? this.trustLength() : undefined;
    const e2eHead = state.trust && state.e2e1 ? this.e2eHead() : undefined;
    if (state.trust && (trustLength === undefined || (state.e2e1 && e2eHead === undefined))) {
      this.subscribeTrust(state.userId);
    }
    const rows = full ? this.rowsSince(0) : this.rowsSince(cursor);
    const legacyPeers = state.connPresence ? this.hasLegacyPeers(ws, state) : undefined;
    if (state.connPresence) this.lastLegacyPeers.set(ws, legacyPeers!);
    send(ws, {
      t: "state",
      seq,
      full,
      gcFloor,
      rows,
      presence: this.presenceSnapshot(now),
      ...(trustLength === undefined ? {} : { trust: { length: trustLength, ...(e2eHead ? { e2e: e2eHead } : {}) } }),
      // Shipped clients get the `state` they always got (§8.2).
      ...(state.e2e1 ? { clients: this.clients() } : {}),
      ...(state.notify ? { notify: true } : {}),
      ...(state.connPresence ? { connPresence: true, legacyPeers } : {})
    });
    // Notify already-connected peers: `presence` whenever a `conn_presence`
    // socket is involved (so connection-derived peers learn of joins without
    // waiting for 15s beats), and `presence_mode` ONLY to `conn_presence`
    // sockets whose `legacyPeers` flipped.
    for (const other of this.ctx.getWebSockets()) {
      if (other === ws) continue;
      const otherState = other.deserializeAttachment() as SocketState | null;
      if (!otherState?.ready) continue;
      if (state.device !== "" && (state.connPresence || otherState.connPresence)) {
        send(other, { t: "presence", device: state.device, at: now });
      }
      if (otherState.connPresence) {
        const nextLegacy = this.hasLegacyPeers(other, otherState);
        const prevLegacy = this.lastLegacyPeers.get(other);
        if (prevLegacy === undefined || prevLegacy !== nextLegacy) {
          this.lastLegacyPeers.set(other, nextLegacy);
          send(other, { t: "presence_mode", legacyPeers: nextLegacy });
        }
      }
    }
  }

  // ── devices seen (docs/design/e2e-chats.md §8.2) ──────────────────────────

  /** Record a hello: at most one write per device per `SEEN_WRITE_MS`,
   * unless its caps changed (a device that just updated counts at once). */
  private recordSeen(device: string, caps: string[]): void {
    if (!DEVICE_RE.test(device)) return;
    const sql = this.ctx.storage.sql;
    const now = Date.now();
    const text = JSON.stringify(caps);
    let known = this.seen.get(device);
    if (!known) {
      const raw = [...sql.exec("SELECT at, caps FROM device_seen WHERE device = ?", device)][0];
      if (raw) known = { at: raw.at as number, caps: raw.caps as string };
    }
    if (known && known.caps === text && now - known.at < SEEN_WRITE_MS) {
      this.seen.set(device, known);
      return;
    }
    if (!known) {
      // A new device: drop the expired ones, and the oldest past the cap.
      sql.exec("DELETE FROM device_seen WHERE at < ?", now - SEEN_RETAIN_MS);
      const count = Number([...sql.exec("SELECT COUNT(*) AS n FROM device_seen")][0]?.n ?? 0);
      if (count >= SEEN_TABLE_MAX) {
        sql.exec(
          "DELETE FROM device_seen WHERE device IN (SELECT device FROM device_seen ORDER BY at LIMIT ?)",
          count - SEEN_TABLE_MAX + 1
        );
      }
    }
    sql.exec(
      "INSERT INTO device_seen (device, at, caps) VALUES (?, ?, ?) ON CONFLICT(device) DO UPDATE SET at = excluded.at, caps = excluded.caps",
      device, now, text
    );
    this.seen.set(device, { at: now, caps: text });
  }

  /** Devices seen in the last 90 days, newest first, at most 64. */
  private clients(): { device: string; at: number; caps: string[] }[] {
    return [...this.ctx.storage.sql.exec(
      "SELECT device, at, caps FROM device_seen WHERE at >= ? ORDER BY at DESC, device LIMIT ?",
      Date.now() - SEEN_RETAIN_MS, SEEN_LIST_MAX
    )].map((raw) => ({ device: raw.device as string, at: raw.at as number, caps: JSON.parse(raw.caps as string) as string[] }));
  }

  // ── trust chain head (T1) ─────────────────────────────────────────────────

  private trustLength(): number | undefined {
    const raw = this.getMeta("trustLength");
    return raw === undefined ? undefined : Number(raw);
  }

  private e2eHead(): E2eHead | undefined {
    const raw = this.getMeta("trustE2e");
    return raw === undefined ? undefined : e2eHeadOf(JSON.parse(raw));
  }

  /** Store a chain length (and the E2E head) and tell every capable ready
   * socket. Lengths and the head's `rev` only grow, so a late retry carrying
   * older values is dropped. Plain `trust` sockets hear only of length
   * changes; `e2e1` sockets also of E2E changes, as `trust.e2e`. */
  private applyTrustLength(length: number, e2e?: E2eHead): void {
    const known = this.trustLength();
    const knownE2e = this.e2eHead();
    const grew = known === undefined || length > known;
    const e2eChanged = e2e !== undefined && (knownE2e === undefined || e2e.rev > knownE2e.rev);
    if (!grew && !e2eChanged) return;
    if (grew) this.setMeta("trustLength", String(length));
    if (e2eChanged) this.setMeta("trustE2e", JSON.stringify(e2e));
    const current = grew ? length : known!;
    const head = e2eChanged ? e2e : knownE2e;
    for (const socket of this.ctx.getWebSockets()) {
      const socketState = socket.deserializeAttachment() as SocketState | null;
      if (!socketState?.ready || !socketState.trust) continue;
      if (socketState.e2e1) send(socket, { t: "trust", length: current, ...(head ? { e2e: head } : {}) });
      else if (grew) send(socket, { t: "trust", length });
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
        const body = (await response.json()) as { length?: unknown; e2e?: unknown };
        if (typeof body.length === "number" && Number.isInteger(body.length) && body.length >= 0) {
          this.applyTrustLength(body.length, e2eHeadOf(body.e2e));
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
    let e2e: unknown;
    try {
      ({ length, e2e } = (await request.json()) as { length?: unknown; e2e?: unknown });
    } catch {
      length = undefined;
    }
    if (typeof length !== "number" || !Number.isInteger(length) || length < 0) {
      return json({ error: "bad_length" }, 400);
    }
    this.applyTrustLength(length, e2eHeadOf(e2e));
    return json({ ok: true });
  }

  /** The orphan sweep's view of this room (ops/orphan-sweep.ts). Worker-
   * internal like `/trust-head`: a request with the user header came from a
   * client and is refused.
   *
   * - `GET /internal/chats`: live and tombstoned `chats` ids and every
   *   `chat_wipes` state, and in `rooms` the doc ids every other
   *   room-owning row owns (room-owners.ts; live and tombstoned rows alike),
   *   by kind. Read-only.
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
      const rooms: Record<string, string[]> = {};
      if (KEPT_ROOM_KINDS.length > 0) {
        const marks = KEPT_ROOM_KINDS.map(() => "?").join(", ");
        const kept = this.ctx.storage.sql.exec(`SELECT kind, id FROM rows WHERE kind IN (${marks}) ORDER BY kind, id`, ...KEPT_ROOM_KINDS);
        for (const raw of kept) (rooms[raw.kind as string] ??= []).push(...roomDocIds(raw.kind as string, raw.id as string));
      }
      const rowCount = [...this.ctx.storage.sql.exec("SELECT COUNT(*) AS n FROM rows")][0]?.n as number;
      return json({
        seq: this.seq(), rowCount, live, deleted, wipes: this.wipes.states(),
        backfilled: this.getMeta("chatWipeBackfill") === "1", rooms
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
      this.currentSeq = nextSeq;
      const changes = [...touched].map(([key, after]) => ({ before: originals.get(key), after }));
      this.notifications.observe(changes, device);
      this.wipes.observe(changes, userId);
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
        this.notifications.applyActivity(frame.activity as Record<string, unknown>, ws);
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

  /** Notification `event` / `activity` report over the registry socket (N2):
   * identical validation and state transitions to HTTP `/notifications/*`,
   * replying to the sender only and never closing a healthy socket on an
   * invalid report body. */
  private handleNotify(ws: WebSocket, state: SocketState, frame: Record<string, unknown>): void {
    if (!state.ready || !state.notify) {
      send(ws, { t: "error", code: "bad_frame", message: "notify requires hello with notify capability" });
      return;
    }
    const id = frame.id;
    const path = frame.path;
    if (typeof id !== "string" || id.length === 0 || id.length > 128 ||
        (path !== "event" && path !== "activity")) {
      send(ws, { t: "error", code: "bad_frame", message: "invalid notify frame" });
      return;
    }
    const body = frame.body;
    if (typeof body !== "object" || body === null || Array.isArray(body) ||
        new TextEncoder().encode(JSON.stringify(body)).byteLength > MAX_NOTIFICATION_BODY_BYTES) {
      send(ws, { t: "notified", id, status: 400, body: { error: "invalid_request" } });
      return;
    }
    const reply = this.notifications.handleReport(path, body, ws);
    send(ws, { t: "notified", id, status: reply.status, body: reply.body });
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
      const current = this.seq();
      this.ctx.storage.sql.exec("DELETE FROM rows WHERE deleted = 1 AND del_hlc < ?", horizonHlc);
      // Persist `meta:seq` whenever tombstones are purged so `seq` can never
      // regress across hibernation even if the highest-seq row was purged (W3-2).
      this.setMeta("seq", String(current));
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

const clampParam = (raw: string | null, fallback: number, min: number, max: number): number => {
  if (raw === null) return fallback;
  const parsed = Number(raw);
  if (!Number.isFinite(parsed) || !Number.isInteger(parsed)) return fallback;
  return Math.min(max, Math.max(min, parsed));
};

const json = (value: unknown, status = 200): Response =>
  new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" }
  });
