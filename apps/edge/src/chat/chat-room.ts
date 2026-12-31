/**
 * ChatRoom — one Durable Object per chat session (`chat2/{chatId}`), the
 * dumb authenticated log relay (docs/design/chat2-sync.md B). Modeled
 * line-for-line on RegistryRoom: no loro-wasm import anywhere in this class.
 *
 * The DO's entire job: append opaque update blobs to a seq-ordered log,
 * relay them to live sockets, store one client-built checkpoint blob, and
 * serve both back. All CRDT semantics live in the clients. Cold start is a
 * table read — the s2 wedge class (CPU-limited export/replay in the DO)
 * cannot exist here by construction.
 *
 * Sidecars (`/tail`, `/diff`) are host-PUBLISHED and served verbatim: the DO
 * never materializes anything.
 *
 * Hibernation discipline: ZERO wall-clock timers; ping/pong rides the
 * auto-response pair; the daily alarm does the nightly R2 backup only.
 *
 * Modes (docs/design/e2e-chats.md §5), in `meta.mode`:
 *
 * - `chat2` (absent): the plaintext room, as above.
 * - `e2e1`: an encrypted chat's room (`e2e1/{chatId}`, the route adds
 *   `mode=e2e1`; stored when the room is claimed). Every row, checkpoint and
 *   frontier must be an envelope of the right kind (a 28-byte header check,
 *   e2e/e2e-records.ts `checkHeader`; no key, no cryptography), presence
 *   payloads empty or kind 07, and there are no sidecars. Rows stay opaque.
 * - `stub`: the plaintext room of an encrypted chat after `POST /stub`: one
 *   read-only checkpoint that shipped clients import as a placeholder.
 *   `state` carries `stub: "e2e1"`; pushes answer `bad_push` with the batch
 *   id (shipped clients retire the batch), every other write 409.
 */
import { createBlobStore, type BlobStore } from "../blobs";
import {
  appendRow,
  CHECKPOINT_BLOB,
  commitCheckpoint,
  createChatLogCache,
  ensureChatLog,
  FRONTIER_BLOB,
  getMeta,
  headSeq,
  existingBatchSeq,
  logStats,
  MAX_ROW_BYTES,
  resetChatLogCache,
  rowsAfter,
  setMeta
} from "./chat-log";
import { decodeFrame, encodeFrame, FRAME } from "./chat-frames";
import {
  CHAT_PROBE_PATH,
  CHAT_WIPE_OWNER_HEADER,
  CHAT_WIPE_PATH,
  CHAT_WIPE_QUIET_HEADER,
  deleteChatR2,
  type ChatRoomProbe
} from "./chat-wipe";
import { checkHeader, type Kind } from "../e2e/e2e-records";
import { AUTH_USER_HEADER, json, type Env } from "../env";
import { ID_RE } from "../identifiers";

const DAY_MS = 24 * 60 * 60 * 1000;
/** Inbound frame budget: one pushed row (+ header slack). */
const MAX_FRAME_BYTES = MAX_ROW_BYTES + 8192;
/** Host-published sidecar budget (tail JSON / diff payload). */
const MAX_SIDECAR_BYTES = 4 * 1024 * 1024;
/** Checkpoint upload budget — a REBUILT thin doc is ~KB-to-100s-of-KB scale;
 * 16MB is deliberate headroom over any sane doc, not a target. */
const MAX_CHECKPOINT_BYTES = 16 * 1024 * 1024;
/** Presence beats older than this are swept before relay/stats. */
const PRESENCE_TTL_MS = 30_000;
/** Per-device push quota, rolling window (in-memory; resets on hibernation —
 * it exists to contain a runaway client loop, not to meter honest traffic). */
const QUOTA_WINDOW_MS = 60_000;
const QUOTA_MAX_PUSHES = 300;
const QUOTA_MAX_BYTES = 8 * 1024 * 1024;
/** A stub is one short assistant message (§5.2): a few KB. */
const MAX_STUB_BYTES = 256 * 1024;
/** Hello capability: ephemeral live streaming deltas & peer visibility (W3-4). */
const CAP_EPHEMERAL = "ephemeral";
const CAP_RE = /^[a-z0-9][a-z0-9._-]{0,31}$/;
const MAX_CAPS = 16;

const helloCaps = (raw: unknown): string[] => {
  if (!Array.isArray(raw)) return [];
  const caps: string[] = [];
  for (const value of raw) {
    if (typeof value === "string" && CAP_RE.test(value) && !caps.includes(value)) caps.push(value);
    if (caps.length === MAX_CAPS) break;
  }
  return caps;
};

/** `meta.mode`; absent = `chat2`. */
export type ChatRoomMode = "chat2" | "e2e1" | "stub";
/** What a stub room adds to its `state` header (§5.2). */
export const STUB_STATE = "e2e1";

interface SocketState {
  userId: string;
  device: string;
  /** Set once a valid hello established the session. */
  ready?: boolean;
  /** Dialled through the `e2e1` route. */
  e2e1?: boolean;
  /** The hello declared `caps: ["ephemeral"]`: this client understands
   * `FRAME.stream` (0x0c) and `FRAME.peers` (0x0d) (W3-4). */
  ephemeral?: boolean;
}

interface PeerSummary {
  peers: number;
  allEphemeral: boolean;
}

interface PushOutcome {
  ok: number;
  rejected: number;
  lastOkAt: number;
}

interface QuotaWindow {
  since: number;
  pushes: number;
  bytes: number;
}

export class ChatRoom implements DurableObject {
  private readonly ctx: DurableObjectState;
  private readonly env: Env;
  private blobs: BlobStore;
  /** device → last presence beat (epoch ms). Memory-only by construction. */
  private readonly presence = new Map<string, number>();
  /** device → rolling push quota window. Memory-only. */
  private readonly quotas = new Map<string, QuotaWindow>();
  /** device → push attribution. Rebuilt from `meta:pushOutcomes` on first use,
   * accumulated in memory, flushed on socket close and on the daily alarm.
   * Writing it per push cost one row every time for data no client reads; a
   * hibernation eviction now loses counter precision, never sync state. */
  private outcomes?: Map<string, PushOutcome>;
  private outcomesDirty = false;
  /** Mirror of `meta:backupDirty`. `undefined` = not yet read. The flag is
   * cleared once a day by the alarm, so an unguarded write per push was
   * "set 1 to 1" for every push after the first. */
  private backupDirty?: boolean;
  /** This instance ran `internalWipe`: its tables are gone. The next event
   * recreates them exactly as a fresh instance's constructor would. */
  private wiped = false;
  /** In-memory headSeq, batchId dedupe map, and legacy index flag (W3-2). */
  private readonly logCache = createChatLogCache();
  /** Last `{ peers, allEphemeral }` view sent to each `ephemeral` socket (W3-4). */
  private readonly lastPeerView = new WeakMap<WebSocket, PeerSummary>();
  /** Mirror of `meta.mode`; `undefined` = not yet read. */
  private modeCache?: ChatRoomMode;

  constructor(ctx: DurableObjectState, env: Env) {
    this.ctx = ctx;
    this.env = env;
    ensureChatLog(ctx.storage.sql);
    this.blobs = createBlobStore(ctx.storage.sql);
    // Runtime-answered keepalive; proves nothing about this DO's health.
    // Clients judge liveness by probe frames (same caveat as RegistryRoom).
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  // ── HTTP surface (only reachable through the authed Worker) ──────────────

  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    if (url.pathname === CHAT_WIPE_PATH) return this.internalWipe(request);
    if (url.pathname === CHAT_PROBE_PATH) return this.internalProbe(request);
    this.reopen();
    const userId = request.headers.get(AUTH_USER_HEADER);
    if (!userId) return json({ error: "unauthenticated" }, 401);

    const sql = this.ctx.storage.sql;
    const owner = getMeta(sql, "owner");
    // The route's `mode=e2e1` names the room's mode until the claim stores it.
    const e2e1 = url.searchParams.get("mode") === "e2e1" || this.mode() === "e2e1";
    const claim = () => {
      setMeta(sql, "owner", userId);
      if (e2e1) this.setMode("e2e1");
    };

    if (url.pathname === "/ws") {
      // Claim-on-first-join ownership, then owner-only forever (the s2
      // discipline: chat ids are client-minted, the first authed user to
      // dial one owns it).
      if (owner && owner !== userId) return json({ error: "forbidden" }, 403);
      if (!owner) claim();
      const device = url.searchParams.get("device") ?? "";
      const pair = new WebSocketPair();
      this.ctx.acceptWebSocket(pair[1]);
      const state: SocketState = { userId, device, ...(e2e1 ? { e2e1: true } : {}) };
      pair[1].serializeAttachment(state);
      return new Response(null, { status: 101, webSocket: pair[0] });
    }

    if (url.pathname === "/stub" && request.method === "POST") {
      if (e2e1) return json({ error: "e2e1" }, 409);
      return this.installStub(request, url, userId);
    }

    if (url.pathname === "/checkpoint" && request.method === "POST") {
      if (!owner) claim();
      else if (owner !== userId) return json({ error: "forbidden" }, 403);
      if (this.mode() === "stub") return json({ error: "stub" }, 409);
      const seqCovered = Number(url.searchParams.get("seqCovered") ?? "");
      if (!Number.isInteger(seqCovered) || seqCovered < 0) {
        return json({ error: "bad_seq_covered" }, 400);
      }
      const frontier = decodeBase64(request.headers.get("x-chat2-frontier") ?? "");
      if (frontier === undefined) return json({ error: "bad_frontier" }, 400);
      const body = new Uint8Array(await request.arrayBuffer());
      if (body.byteLength > MAX_CHECKPOINT_BYTES) return json({ error: "too_large" }, 413);
      if (e2e1) {
        const refused = refusal(body, "checkpoint") ?? refusal(frontier, "frontier");
        if (refused) return json({ error: "bad_envelope", reason: refused }, 400);
      }
      const outcome = commitCheckpoint(
        sql,
        this.blobs,
        seqCovered,
        frontier,
        body,
        Date.now(),
        this.logCache
      );
      if (!outcome.ok) return json({ error: outcome.error }, 409);
      this.markBackupDirty();
      return json({ ok: true, seqFloor: outcome.seqFloor, pruned: outcome.pruned });
    }

    if (url.pathname === "/checkpoint" && request.method === "GET") {
      if (!owner) return json({ error: "not_found" }, 404);
      if (owner !== userId) return json({ error: "forbidden" }, 403);
      const bytes = this.blobs.get(CHECKPOINT_BLOB);
      if (!bytes) return json({ error: "not_found" }, 404);
      // Range-resumable (bytes=N- only): a 1MB load over a 1.2Mbps link that
      // dies at byte 800k resumes, where s2's export-per-join restarted.
      const range = parseRangeStart(request.headers.get("range"));
      if (range !== null && range >= bytes.byteLength) {
        return new Response(null, {
          status: 416,
          headers: { "content-range": `bytes */${bytes.byteLength}` }
        });
      }
      const body = range !== null ? bytes.subarray(range) : bytes;
      const headers = new Headers({
        "content-type": "application/octet-stream",
        "content-length": String(body.byteLength),
        "accept-ranges": "bytes",
        "x-chat2-checkpoint-seq": getMeta(sql, "checkpointSeq") ?? "0"
      });
      if (range !== null) {
        headers.set(
          "content-range",
          `bytes ${range}-${bytes.byteLength - 1}/${bytes.byteLength}`
        );
      }
      return new Response(body, { status: range !== null ? 206 : 200, headers });
    }

    if (url.pathname === "/rows" && request.method === "GET") {
      // HTTPS is a first-contact transport too. Claim before reading so a
      // network that cannot complete WebSocket can still bootstrap a new chat.
      if (!owner) claim();
      else if (owner !== userId) return json({ error: "forbidden" }, 403);
      // Plain HTTPS pull collapses the WS connect → hello → state →
      // rows-request → backfill sequence into one request. The response is
      // length-prefixed chat frames so clients reuse the WS decoder.
      const afterRaw = Number(url.searchParams.get("after") ?? "0");
      const after = Number.isInteger(afterRaw) && afterRaw >= 0 ? afterRaw : 0;
      const device = url.searchParams.get("device") ?? "";
      const exclude =
        url.searchParams.get("excludeOwn") === "1" && device !== "" ? device : undefined;
      const stats = logStats(sql, this.logCache);
      const frontier = this.blobs.get(FRONTIER_BLOB) ?? new Uint8Array(0);
      const frames: Uint8Array[] = [encodeFrame(FRAME.state, this.stateHeader(stats), frontier)];
      // This endpoint buffers its response, unlike the WS path. Stop before
      // the response becomes unbounded; omitting rowsDone makes the client
      // resume from its last contiguous cursor on the next pull.
      const ROWS_BODY_CAP = 4 * 1024 * 1024;
      let bodyBytes = 0;
      let truncated = false;
      for (const row of rowsAfter(sql, after, exclude)) {
        const frame = encodeFrame(
          FRAME.row,
          { seq: row.seq, device: row.device, batchId: row.batchId },
          row.bytes
        );
        bodyBytes += 4 + frame.length;
        if (bodyBytes > ROWS_BODY_CAP) {
          truncated = true;
          break;
        }
        frames.push(frame);
      }
      if (!truncated) frames.push(encodeFrame(FRAME.rowsDone, { headSeq: headSeq(sql, this.logCache) }));
      const total = frames.reduce((n, frame) => n + 4 + frame.length, 0);
      const body = new Uint8Array(total);
      const view = new DataView(body.buffer);
      let offset = 0;
      for (const frame of frames) {
        view.setUint32(offset, frame.length, true);
        body.set(frame, offset + 4);
        offset += 4 + frame.length;
      }
      return new Response(body, {
        headers: {
          "content-type": "application/octet-stream",
          "content-length": String(body.byteLength)
        }
      });
    }

    if (url.pathname === "/rows" && request.method === "POST") {
      if (!owner) claim();
      else if (owner !== userId) return json({ error: "forbidden" }, 403);
      if (this.mode() === "stub") {
        this.recordPush(url.searchParams.get("device") ?? "", false);
        return json({ error: "stub" }, 409);
      }
      // Plain HTTPS push is the WS push twin. The unique batch id makes
      // retries exactly-once in effect.
      const device = url.searchParams.get("device") ?? "";
      const batchId = url.searchParams.get("batchId") ?? "";
      if (batchId === "" || batchId.length > 128) {
        this.recordPush(device, false);
        return json({ error: "bad_push" }, 400);
      }
      const declared = Number(request.headers.get("content-length") ?? "0");
      if (declared > MAX_ROW_BYTES + 4096) {
        this.recordPush(device, false);
        return json({ error: "too_large" }, 413);
      }
      const payload = new Uint8Array(await request.arrayBuffer());
      const refused = e2e1 ? refusal(payload, "row") : undefined;
      if (refused) {
        this.recordPush(device, false);
        return json({ error: "bad_push", reason: refused, batchId }, 400);
      }
      const duplicateSeq = existingBatchSeq(sql, batchId, this.logCache);
      if (duplicateSeq !== undefined) return json({ batchId, seq: duplicateSeq, dup: true });
      if (!this.admitQuota(device, payload.byteLength)) {
        this.recordPush(device, false);
        return json({ error: "quota" }, 429);
      }
      const outcome = appendRow(sql, device, batchId, payload, Date.now(), this.logCache);
      if (!outcome.ok) {
        this.recordPush(device, false);
        return json({ error: outcome.error }, outcome.error === "too_large" ? 413 : 400);
      }
      this.recordPush(device, true);
      if (!outcome.dup) {
        this.markBackupDirty();
        for (const socket of this.ctx.getWebSockets()) {
          const socketState = socket.deserializeAttachment() as SocketState | null;
          if (!socketState?.ready) continue;
          send(socket, FRAME.row, { seq: outcome.seq, device, batchId }, payload);
        }
      }
      return json({ batchId, seq: outcome.seq, dup: outcome.dup });
    }

    if ((url.pathname === "/tail" || url.pathname === "/diff") && request.method === "PUT") {
      if (!owner) return json({ error: "not_found" }, 404);
      if (owner !== userId) return json({ error: "forbidden" }, 403);
      // Sidecars are plaintext by nature; an encrypted chat has none (§5.1).
      if (e2e1) return json({ error: "e2e1" }, 400);
      if (this.mode() === "stub") return json({ error: "stub" }, 409);
      const name = url.pathname === "/tail" ? "sidecar-tail" : "sidecar-diff";
      const body = new Uint8Array(await request.arrayBuffer());
      if (body.byteLength > MAX_SIDECAR_BYTES) return json({ error: "too_large" }, 413);
      this.blobs.put(name, body);
      setMeta(sql, `${name}-type`, request.headers.get("content-type") ?? "application/json");
      return json({ ok: true, bytes: body.byteLength });
    }

    if ((url.pathname === "/tail" || url.pathname === "/diff") && request.method === "GET") {
      if (!owner) return json({ error: "not_found" }, 404);
      if (owner !== userId) return json({ error: "forbidden" }, 403);
      const name = url.pathname === "/tail" ? "sidecar-tail" : "sidecar-diff";
      const bytes = this.blobs.get(name);
      if (!bytes) return json({ error: "not_found" }, 404);
      return new Response(bytes, {
        headers: {
          "content-type": getMeta(sql, `${name}-type`) ?? "application/json",
          "content-length": String(bytes.byteLength)
        }
      });
    }

    if (url.pathname === "/stats" && request.method === "GET") {
      if (!owner) return json({ error: "not_found" }, 404);
      if (owner !== userId) return json({ error: "forbidden" }, 403);
      this.sweepPresence();
      return json({
        ...logStats(sql, this.logCache),
        mode: this.mode(),
        connectedSockets: this.ctx.getWebSockets().length,
        presence: Object.fromEntries(this.presence),
        // The ONLY per-device attribution surface. Served from
        // memory: the table holds everything flushed so far, the map holds
        // that plus this instance's unflushed delta.
        pushOutcomes: Object.fromEntries(this.loadOutcomes()) as Record<string, PushOutcome>,
        lastBackupSeq: Number(getMeta(sql, "backupSeq") ?? "0")
      });
    }

    if (url.pathname === "/reset" && request.method === "POST") {
      if (!owner) return json({ error: "not_found" }, 404);
      if (owner !== userId) return json({ error: "forbidden" }, 403);
      // A stub stays until the chat is deleted (§5.2).
      if (this.mode() === "stub") return json({ error: "stub" }, 409);
      // Operator wipe. Recovery is host-driven: the host detects
      // `headSeq < cursor` on its next hello and re-seeds via checkpoint —
      // same shape as the registry reset recipe.
      sql.exec("DELETE FROM rows");
      sql.exec("DELETE FROM meta");
      sql.exec("DELETE FROM blobs");
      // Memory mirrors of the meta rows just wiped. An `e2e1` room stays one:
      // the next claim through its route stores the mode again.
      resetChatLogCache(this.logCache);
      this.outcomes = new Map();
      this.outcomesDirty = false;
      this.backupDirty = false;
      this.modeCache = undefined;
      for (const ws of this.ctx.getWebSockets()) {
        try {
          ws.close(4410, "chat room reset");
        } catch {
          /* already gone */
        }
      }
      return json({ ok: true });
    }

    return json({ error: "not found" }, 404);
  }

  // ── modes (docs/design/e2e-chats.md §5) ─────────────────────────────────

  private mode(): ChatRoomMode {
    if (this.modeCache === undefined) {
      const stored = this.wiped ? undefined : getMeta(this.ctx.storage.sql, "mode");
      this.modeCache = stored === "e2e1" || stored === "stub" ? stored : "chat2";
    }
    return this.modeCache;
  }

  private setMode(mode: Exclude<ChatRoomMode, "chat2">): void {
    if (this.mode() === mode) return;
    setMeta(this.ctx.storage.sql, "mode", mode);
    this.modeCache = mode;
  }

  /** The `state` header: log metadata, plus `stub` in a stub room. */
  private stateHeader(stats: ReturnType<typeof logStats>): Record<string, unknown> {
    return {
      headSeq: stats.headSeq,
      seqFloor: stats.seqFloor,
      checkpointSeq: stats.checkpointSeq,
      checkpointSize: stats.checkpointSize,
      rowCount: stats.rowCount,
      rowBytes: stats.rowBytes,
      ...(this.mode() === "stub" ? { stub: STUB_STATE } : {})
    };
  }

  /** `POST /stub?chatId=` (§5.2): replace this plaintext room's content with
   * a stub, keeping its owner and `headSeq`, then delete its R2 backup and
   * the chat's tool-output blobs. Idempotent: posting again replaces the
   * stub; an R2 failure answers 502 and the host retries. */
  private async installStub(request: Request, url: URL, userId: string): Promise<Response> {
    const chatId = url.searchParams.get("chatId") ?? "";
    if (!ID_RE.test(chatId)) return json({ error: "bad_chat" }, 400);
    const names = this.env.CHAT_ROOMS;
    if (names && names.idFromName(`chat2/${chatId}`).toString() !== this.ctx.id.toString()) {
      return json({ error: "bad_chat" }, 400);
    }
    const frontier = decodeBase64(request.headers.get("x-chat2-frontier") ?? "");
    if (frontier === undefined) return json({ error: "bad_frontier" }, 400);
    const declared = Number(request.headers.get("content-length") ?? "0");
    if (declared > MAX_STUB_BYTES) return json({ error: "too_large" }, 413);
    const body = new Uint8Array(await request.arrayBuffer());
    if (body.byteLength > MAX_STUB_BYTES) return json({ error: "too_large" }, 413);
    if (body.byteLength === 0) return json({ error: "empty" }, 400);
    // A stub is a plaintext Loro snapshot for shipped clients: never an envelope.
    if (checkHeader(body) !== "not_envelope" || checkHeader(frontier) !== "not_envelope") {
      return json({ error: "stub_is_envelope" }, 400);
    }
    const installed = await this.ctx.blockConcurrencyWhile(async () => {
      const sql = this.ctx.storage.sql;
      const owner = getMeta(sql, "owner");
      if (owner && owner !== userId) return json({ error: "forbidden" }, 403);
      if (this.mode() === "e2e1") return json({ error: "e2e1" }, 409);
      const head = headSeq(sql, this.logCache);
      for (const ws of this.ctx.getWebSockets()) {
        try {
          ws.close(4410, "chat encrypted");
        } catch {
          /* already gone */
        }
      }
      await this.ctx.storage.deleteAlarm();
      sql.exec("DELETE FROM rows");
      sql.exec("DELETE FROM blobs");
      sql.exec("DELETE FROM meta");
      const now = Date.now();
      setMeta(sql, "owner", userId);
      setMeta(sql, "mode", "stub");
      for (const key of ["headSeq", "seqFloor", "checkpointSeq"]) setMeta(sql, key, String(head));
      setMeta(sql, "checkpointSize", String(body.byteLength));
      setMeta(sql, "checkpointAt", String(now));
      this.blobs.put(CHECKPOINT_BLOB, body);
      this.blobs.put(FRONTIER_BLOB, frontier);
      // Memory mirrors of what was just replaced.
      resetChatLogCache(this.logCache);
      this.logCache.headSeq = head;
      this.logCache.batchIds = new Map();
      this.modeCache = "stub";
      this.outcomes = new Map();
      this.outcomesDirty = false;
      this.backupDirty = false;
      this.presence.clear();
      this.quotas.clear();
      return head;
    });
    if (installed instanceof Response) return installed;
    let deleted: number;
    try {
      deleted = await deleteChatR2(this.env.BLOBS, { doId: this.ctx.id.toString(), chatId, userId, legacy: true });
    } catch (err) {
      return json({ error: "r2", message: String(err).slice(0, 200) }, 502);
    }
    return json({ ok: true, headSeq: installed, r2Deleted: deleted });
  }

  // ── deleted-chat wipe (docs/design/cloud-delete.md) ──────────────────────

  /** `POST /internal/wipe` from the owner's RegistryRoom (or an operator
   * sweep): drop every table and the alarm. Worker-internal only — the chat2
   * route never forwards this path, and a request carrying the Worker's user
   * header came from a client, so it is refused. With
   * `x-cypher-wipe-owner`, a room claimed by anybody else is left alone (409).
   * Nothing is written afterwards: an empty room bills no storage. */
  private async internalWipe(request: Request): Promise<Response> {
    if (request.headers.get(AUTH_USER_HEADER)) return json({ error: "not found" }, 404);
    if (request.method !== "POST") return json({ error: "method not allowed" }, 405);
    this.reopen();
    const owner = getMeta(this.ctx.storage.sql, "owner") ?? null;
    const expected = request.headers.get(CHAT_WIPE_OWNER_HEADER);
    if (expected !== null && owner !== null && owner !== expected) {
      return json({ error: "foreign" }, 409);
    }
    const quietRaw = request.headers.get(CHAT_WIPE_QUIET_HEADER);
    if (quietRaw !== null) {
      // The sweep's idle guard: any socket or any write since `quietSince`
      // means somebody still uses this room. Unparseable = refuse.
      const quietSince = Number(quietRaw);
      const probe = this.probe();
      if (!Number.isFinite(quietSince) || probe.sockets > 0 || probe.lastActivityAt >= quietSince) {
        return json({ error: "active" }, 409);
      }
    }
    for (const ws of this.ctx.getWebSockets()) {
      try {
        ws.close(4410, "chat deleted");
      } catch {
        /* already gone */
      }
    }
    await this.ctx.storage.deleteAlarm();
    await this.ctx.storage.deleteAll();
    // Memory mirrors of what was just dropped; nothing left to flush.
    resetChatLogCache(this.logCache);
    this.outcomes = new Map();
    this.outcomesDirty = false;
    this.backupDirty = false;
    this.presence.clear();
    this.quotas.clear();
    this.modeCache = undefined;
    this.wiped = true;
    return json({ ok: true, owner });
  }

  /** `GET /internal/probe` from the orphan sweep (ops/orphan-sweep.ts):
   * owner, activity and size, read-only. Worker-internal like the wipe. */
  private async internalProbe(request: Request): Promise<Response> {
    if (request.headers.get(AUTH_USER_HEADER)) return json({ error: "not found" }, 404);
    if (request.method !== "GET") return json({ error: "method not allowed" }, 405);
    return json({ ...this.probe(), alarm: this.wiped ? null : await this.ctx.storage.getAlarm() });
  }

  private probe(): ChatRoomProbe {
    const sql = this.ctx.storage.sql;
    if (this.wiped) {
      // Tables are gone on this instance; reading them would recreate nothing
      // but would throw. An empty answer is the truth.
      return { owner: null, headSeq: 0, rowCount: 0, rowBytes: 0, blobBytes: 0, lastActivityAt: 0,
        sockets: this.ctx.getWebSockets().length, alarm: null, databaseSize: sql.databaseSize, mode: "chat2" };
    }
    const stats = logStats(sql, this.logCache);
    const newest = [...sql.exec("SELECT COALESCE(MAX(received_at), 0) AS t FROM rows")][0]?.t as number;
    const blobBytes = [...sql.exec("SELECT COALESCE(SUM(LENGTH(bytes)), 0) AS b FROM blobs")][0]?.b as number;
    return {
      owner: getMeta(sql, "owner") ?? null,
      headSeq: stats.headSeq,
      rowCount: stats.rowCount,
      rowBytes: stats.rowBytes,
      blobBytes,
      lastActivityAt: Math.max(newest, stats.checkpointAt),
      sockets: this.ctx.getWebSockets().length,
      alarm: null,
      databaseSize: sql.databaseSize,
      mode: this.mode()
    };
  }

  /** After a wipe, a later event on the same instance (a straggler dialing
   * the deleted chat) gets the tables back, as a fresh instance would. */
  private reopen(): void {
    if (!this.wiped) return;
    this.wiped = false;
    resetChatLogCache(this.logCache);
    ensureChatLog(this.ctx.storage.sql);
    this.blobs = createBlobStore(this.ctx.storage.sql);
  }

  // ── WebSocket protocol (binary frames, chat-frames.ts) ───────────────────

  async webSocketMessage(ws: WebSocket, message: ArrayBuffer | string): Promise<void> {
    this.reopen();
    if (typeof message === "string") {
      ws.close(1003, "binary frames only");
      return;
    }
    if (message.byteLength > MAX_FRAME_BYTES) {
      ws.close(1009, "frame too large");
      return;
    }
    const frame = decodeFrame(new Uint8Array(message));
    const state = ws.deserializeAttachment() as SocketState;
    if (!frame) {
      send(ws, FRAME.error, { code: "bad_frame", message: "malformed frame" });
      return;
    }
    switch (frame.type) {
      case FRAME.hello:
        this.handleHello(ws, state, frame.header);
        return;
      case FRAME.rowsReq:
        this.handleRowsReq(ws, state, frame.header);
        return;
      case FRAME.push:
        this.handlePush(ws, state, frame.header, frame.payload);
        return;
      case FRAME.presence:
        this.handlePresence(ws, state, frame.header, frame.payload);
        return;
      case FRAME.stream:
        this.handleStream(ws, state, frame.payload);
        return;
      case FRAME.probe:
        send(ws, FRAME.probeOk, { headSeq: headSeq(this.ctx.storage.sql, this.logCache) });
        return;
      default:
        send(ws, FRAME.error, { code: "bad_frame", message: `unexpected type ${frame.type}` });
    }
  }

  async webSocketClose(ws: WebSocket): Promise<void> {
    this.handleSocketDisconnect(ws);
  }

  async webSocketError(ws: WebSocket): Promise<void> {
    this.handleSocketDisconnect(ws);
  }

  private handleSocketDisconnect(ws: WebSocket): void {
    // Rows are written synchronously on push; only the attribution counters
    // are buffered, and this is their convergence point.
    this.flushOutcomes();
    this.lastPeerView.delete(ws);
    const closingState = ws.deserializeAttachment() as SocketState | null;
    if (closingState?.ready) {
      this.notifyPeerViews(ws, ws);
    }
  }

  /** Compute `{ peers, allEphemeral }` from `forWs`'s perspective across all
   * live ready sockets (survives DO hibernation via attachments). */
  private peerSummary(forWs: WebSocket, forState: SocketState, excludeWs?: WebSocket): PeerSummary {
    const devices = new Set<string>();
    let anonCount = 0;
    let allEphemeral = true;
    for (const other of this.ctx.getWebSockets()) {
      if (other === forWs || other === excludeWs) continue;
      const otherState = other.deserializeAttachment() as SocketState | null;
      if (!otherState?.ready) continue;
      if (forState.device !== "" && otherState.device === forState.device) continue;
      if (otherState.device !== "") {
        devices.add(otherState.device);
      } else {
        anonCount += 1;
      }
      if (!otherState.ephemeral) allEphemeral = false;
    }
    return { peers: devices.size + anonCount, allEphemeral };
  }

  /** Notify every OTHER ready `ephemeral`-capable socket whose peer view
   * changed (or had no cached view after hibernation). Never sends `0x0d` to
   * legacy sockets. */
  private notifyPeerViews(triggerWs: WebSocket, excludeWs?: WebSocket): void {
    for (const socket of this.ctx.getWebSockets()) {
      if (socket === triggerWs || socket === excludeWs) continue;
      const socketState = socket.deserializeAttachment() as SocketState | null;
      if (!socketState?.ready || !socketState.ephemeral) continue;
      const view = this.peerSummary(socket, socketState, excludeWs);
      const prev = this.lastPeerView.get(socket);
      if (!prev || prev.peers !== view.peers || prev.allEphemeral !== view.allEphemeral) {
        this.lastPeerView.set(socket, view);
        send(socket, FRAME.peers, { allEphemeral: view.allEphemeral, peers: view.peers });
      }
    }
  }

  private handleHello(ws: WebSocket, state: SocketState, header: Record<string, unknown>): void {
    if (typeof header.device === "string" && header.device.length > 0) {
      state.device = header.device;
    }
    state.ready = true;
    const caps = helloCaps(header.caps);
    state.ephemeral = caps.includes(CAP_EPHEMERAL);
    ws.serializeAttachment(state);
    const sql = this.ctx.storage.sql;
    const stats = logStats(sql, this.logCache);
    const frontier = this.blobs.get(FRONTIER_BLOB) ?? new Uint8Array(0);
    const baseHeader = this.stateHeader(stats);
    let stateHeader = baseHeader;
    if (state.ephemeral) {
      const summary = this.peerSummary(ws, state);
      this.lastPeerView.set(ws, summary);
      stateHeader = {
        ...baseHeader,
        ephemeral: true,
        peers: summary.peers,
        allEphemeral: summary.allEphemeral
      };
    }
    // Metadata + frontier only — the CLIENT decides what to load next
    // (frontier included in local doc → rows only; not included → GET
    // /checkpoint first; cursor > headSeq → server lost state, re-seed).
    send(ws, FRAME.state, stateHeader, frontier);
    this.notifyPeerViews(ws);
  }

  private handleRowsReq(ws: WebSocket, state: SocketState, header: Record<string, unknown>): void {
    if (!state.ready) {
      send(ws, FRAME.error, { code: "hello_first", message: "rows before hello" });
      return;
    }
    const after = typeof header.after === "number" && header.after >= 0 ? header.after : 0;
    const exclude = header.excludeOwn === true ? state.device : undefined;
    const sql = this.ctx.storage.sql;
    for (const row of rowsAfter(sql, after, exclude)) {
      send(ws, FRAME.row, { seq: row.seq, device: row.device, batchId: row.batchId }, row.bytes);
    }
    send(ws, FRAME.rowsDone, { headSeq: headSeq(sql, this.logCache) });
  }

  private handlePush(
    ws: WebSocket,
    state: SocketState,
    header: Record<string, unknown>,
    payload: Uint8Array
  ): void {
    const batchId = typeof header.batchId === "string" ? header.batchId : "";
    // Push errors carry the batchId so clients can RETIRE permanently
    // rejected batches from their replay queues (an unretireable batch
    // replays on every reconnect forever — the wedge class this replaces).
    if (!state.ready || batchId === "" || batchId.length > 128) {
      this.recordPush(state.device, false);
      send(ws, FRAME.error, { code: "bad_push", message: "hello first / malformed push", batchId });
      return;
    }
    // A stub refuses with the code both shipped clients retire a batch on
    // (§2.1); an `e2e1` room refuses anything but a row envelope.
    if (this.mode() === "stub") {
      this.recordPush(state.device, false);
      send(ws, FRAME.error, { code: "bad_push", message: "encrypted chat: update Cypher", batchId });
      return;
    }
    const refused = this.socketE2e1(state) ? refusal(payload, "row") : undefined;
    if (refused) {
      this.recordPush(state.device, false);
      send(ws, FRAME.error, { code: "bad_push", message: `not a row envelope: ${refused}`, batchId });
      return;
    }
    const existingSeq = existingBatchSeq(this.ctx.storage.sql, batchId, this.logCache);
    if (existingSeq !== undefined) {
      send(ws, FRAME.ack, { batchId, seq: existingSeq, dup: true });
      return;
    }
    if (!this.admitQuota(state.device, payload.byteLength)) {
      this.recordPush(state.device, false);
      send(ws, FRAME.error, { code: "quota", message: "per-device push quota exceeded", batchId });
      return;
    }
    const sql = this.ctx.storage.sql;
    const outcome = appendRow(sql, state.device, batchId, payload, Date.now(), this.logCache);
    if (!outcome.ok) {
      this.recordPush(state.device, false);
      send(ws, FRAME.error, {
        code: outcome.error,
        message: `push rejected: ${outcome.error}`,
        batchId
      });
      return;
    }
    this.recordPush(state.device, true);
    if (!outcome.dup) {
      this.markBackupDirty();
      // Live relay to every OTHER ready socket — the sender has its own
      // bytes; it gets the ack (contrast RegistryRoom, whose LWW merge means
      // the sender must see the merged truth — here bytes are opaque and
      // Loro convergence is the client's business).
      for (const socket of this.ctx.getWebSockets()) {
        if (socket === ws) continue;
        const socketState = socket.deserializeAttachment() as SocketState | null;
        if (!socketState?.ready) continue;
        send(
          socket,
          FRAME.row,
          { seq: outcome.seq, device: state.device, batchId },
          payload
        );
      }
    }
    send(ws, FRAME.ack, { batchId, seq: outcome.seq, dup: outcome.dup });
  }

  private handlePresence(
    ws: WebSocket,
    state: SocketState,
    header: Record<string, unknown>,
    payload: Uint8Array
  ): void {
    if (!state.ready || state.device === "") return;
    // An `e2e1` room relays only an empty payload or a presence envelope
    // (§4.7). Dropped quietly: presence has no batch to retire.
    if (this.socketE2e1(state) && payload.byteLength > 0 && refusal(payload, "presence")) return;
    const at = typeof header.at === "number" ? header.at : Date.now();
    this.presence.set(state.device, at);
    this.sweepPresence();
    // Broadcast-only relay of the opaque payload — no EphemeralStore, no
    // storage; a device that joins later simply waits for the next beat.
    for (const socket of this.ctx.getWebSockets()) {
      if (socket === ws) continue;
      const socketState = socket.deserializeAttachment() as SocketState | null;
      if (!socketState?.ready) continue;
      send(socket, FRAME.presence, { device: state.device, at }, payload);
    }
  }

  /** Pure in-memory WebSocket relay for ephemeral streaming deltas (W3-4):
   * 0 SQLite writes, 0 backupDirty, 0 outcomes, no ack, never sent to legacy
   * sockets without `ephemeral`. */
  private handleStream(ws: WebSocket, state: SocketState, payload: Uint8Array): void {
    if (!state.ready || !state.ephemeral) {
      send(ws, FRAME.error, {
        code: "bad_stream",
        message: "stream requires hello with ephemeral capability"
      });
      return;
    }
    if (this.mode() === "stub") {
      send(ws, FRAME.error, {
        code: "bad_stream",
        message: "encrypted chat: update Cypher"
      });
      return;
    }
    if (payload.byteLength === 0) {
      send(ws, FRAME.error, { code: "bad_stream", message: "empty stream payload" });
      return;
    }
    if (payload.byteLength > MAX_ROW_BYTES) {
      send(ws, FRAME.error, { code: "too_large", message: "stream payload exceeds max row bytes" });
      return;
    }
    const refused = this.socketE2e1(state) ? refusal(payload, "row") : undefined;
    if (refused) {
      send(ws, FRAME.error, { code: "bad_stream", message: `not a row envelope: ${refused}` });
      return;
    }
    for (const socket of this.ctx.getWebSockets()) {
      if (socket === ws) continue;
      const socketState = socket.deserializeAttachment() as SocketState | null;
      if (!socketState?.ready || !socketState.ephemeral) continue;
      send(socket, FRAME.stream, { device: state.device }, payload);
    }
  }

  private socketE2e1(state: SocketState): boolean {
    return state.e2e1 === true || this.mode() === "e2e1";
  }

  private sweepPresence(): void {
    const horizon = Date.now() - PRESENCE_TTL_MS;
    for (const [device, at] of this.presence) {
      if (at < horizon) this.presence.delete(device);
    }
  }

  /** Rolling per-device quota. True = admitted. */
  private admitQuota(device: string, bytes: number): boolean {
    const now = Date.now();
    const key = device === "" ? "(unknown)" : device;
    let window = this.quotas.get(key);
    if (!window || now - window.since > QUOTA_WINDOW_MS) {
      window = { since: now, pushes: 0, bytes: 0 };
      this.quotas.set(key, window);
    }
    window.pushes += 1;
    window.bytes += bytes;
    return window.pushes <= QUOTA_MAX_PUSHES && window.bytes <= QUOTA_MAX_BYTES;
  }

  /** Rebuild the counters from the table once per instance (one read). */
  private loadOutcomes(): Map<string, PushOutcome> {
    if (!this.outcomes) {
      const stored = JSON.parse(getMeta(this.ctx.storage.sql, "pushOutcomes") ?? "{}") as Record<
        string,
        PushOutcome
      >;
      this.outcomes = new Map(Object.entries(stored));
    }
    return this.outcomes;
  }

  private flushOutcomes(): void {
    if (!this.outcomesDirty || !this.outcomes) return;
    setMeta(
      this.ctx.storage.sql,
      "pushOutcomes",
      JSON.stringify(Object.fromEntries(this.outcomes))
    );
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
      this.backupDirty = getMeta(this.ctx.storage.sql, "backupDirty") === "1";
    }
    if (!this.backupDirty) {
      setMeta(this.ctx.storage.sql, "backupDirty", "1");
      this.backupDirty = true;
    }
    void this.ctx.storage.getAlarm().then((existing) => {
      if (existing === null) void this.ctx.storage.setAlarm(Date.now() + DAY_MS);
    });
  }

  /** Daily alarm: nightly R2 backup, seq-monotonic so a reset-and-reseeding
   * room can never replace the last good copy with a hollow one. */
  async alarm(): Promise<void> {
    if (this.wiped) return; // deleted: nothing to back up, and no re-arm
    if (this.mode() === "stub") return; // the stub's plaintext room keeps no backup
    const sql = this.ctx.storage.sql;
    this.flushOutcomes(); // converge attribution even on an idle-backup pass
    if (getMeta(sql, "backupDirty") !== "1") {
      this.backupDirty = false;
      return; // idle: stop the chain
    }
    const head = headSeq(sql, this.logCache);
    if (head > Number(getMeta(sql, "backupSeq") ?? "0")) {
      const rows = [...rowsAfter(sql, 0)].map((row) => ({
        seq: row.seq,
        device: row.device,
        batchId: row.batchId,
        bytes: encodeBase64(row.bytes)
      }));
      const checkpoint = this.blobs.get(CHECKPOINT_BLOB);
      const frontier = this.blobs.get(FRONTIER_BLOB);
      await this.env.BLOBS.put(
        `backup/chat2/${this.ctx.id.toString()}/latest.json`,
        JSON.stringify({
          at: Date.now(),
          ...logStats(sql, this.logCache),
          checkpoint: checkpoint ? encodeBase64(checkpoint) : null,
          frontier: frontier ? encodeBase64(frontier) : null,
          rows
        })
      );
      setMeta(sql, "backupSeq", String(head));
    }
    setMeta(sql, "backupDirty", "0");
    this.backupDirty = false;
  }
}

/** Why `bytes` is not an envelope of `kind` (§4.2), or `undefined`. */
const refusal = (bytes: Uint8Array, kind: Kind): string | undefined => checkHeader(bytes, kind);

const send = (
  ws: WebSocket,
  type: (typeof FRAME)[keyof typeof FRAME],
  header: Record<string, unknown>,
  payload?: Uint8Array
): void => {
  try {
    const frame = encodeFrame(type, header, payload);
    ws.send(frame.buffer.slice(frame.byteOffset, frame.byteOffset + frame.byteLength) as ArrayBuffer);
  } catch {
    /* socket already gone; hibernation API cleans it up */
  }
};

/** `bytes=N-` (open-ended resume) only; anything fancier is ignored → 200. */
const parseRangeStart = (header: string | null): number | null => {
  const match = header?.match(/^bytes=(\d+)-$/);
  if (!match) return null;
  const start = Number(match[1]);
  return Number.isSafeInteger(start) && start > 0 ? start : null;
};

const encodeBase64 = (bytes: Uint8Array): string => {
  let bin = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(bin);
};

/** Standard base64 (empty string ⇒ empty frontier). `undefined` = malformed. */
const decodeBase64 = (text: string): Uint8Array | undefined => {
  try {
    const bin = atob(text);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  } catch {
    return undefined;
  }
};
