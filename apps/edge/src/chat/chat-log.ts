/**
 * chat2 log storage (docs/design/chat2-sync.md B) — the dumb-relay data
 * model, pure over a DO's SqlStorage + BlobStore so the workerd test tier
 * exercises it against real SQLite (the ~2MB value-cap runtime).
 *
 * The room is an append-only log of opaque Loro update blobs plus one
 * client-written checkpoint blob. No wasm, no replay, no materialization:
 * cold start is a table read, so the s2 wedge class (CPU-limited history
 * replay in the DO) cannot exist here by construction.
 */

import type { BlobStore } from "../blobs";

/** Per-row byte cap, rejected at the frame header. Post-strip updates are
 * KB-scale; a full checkpoint travels over HTTP, never as a row. Well under
 * the ~2MB SQL value cap (SQLITE_TOOBIG), so rows are never chunked. */
export const MAX_ROW_BYTES = 1024 * 1024;

/** Blob-store names for the checkpoint payload and its frontier. */
export const CHECKPOINT_BLOB = "checkpoint";
export const FRONTIER_BLOB = "checkpoint-frontier";

interface LogRow {
  seq: number;
  device: string;
  batchId: string;
  bytes: Uint8Array;
}

/** Per-DO-instance in-memory cache for `chat-log` (W3-2): avoids writing
 * `meta:headSeq` on every push and avoids a SQLite `UNIQUE(batch_id)`
 * autoindex write on every INSERT/DELETE while preserving exact idempotent
 * dedupe and lossless hibernation recovery. */
export interface ChatLogCache {
  headSeq?: number;
  batchIds?: Map<string, number>;
  /** True once `rows` has been confirmed free of any legacy `UNIQUE` autoindex. */
  rowsIndexClean?: boolean;
}

export const createChatLogCache = (): ChatLogCache => ({});

export const resetChatLogCache = (cache: ChatLogCache): void => {
  cache.headSeq = undefined;
  cache.batchIds = undefined;
  cache.rowsIndexClean = undefined;
};

const CREATE_ROWS_SQL =
  "CREATE TABLE IF NOT EXISTS rows (seq INTEGER PRIMARY KEY, device TEXT NOT NULL, batch_id TEXT NOT NULL, bytes BLOB NOT NULL, received_at INTEGER NOT NULL)";

export const ensureChatLog = (sql: SqlStorage): void => {
  sql.exec(CREATE_ROWS_SQL);
  sql.exec("CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)");
};

/** True when `rows` still carries a legacy `UNIQUE(batch_id)` autoindex. */
export const hasLegacyRowsIndex = (sql: SqlStorage): boolean =>
  [...sql.exec("SELECT 1 FROM sqlite_master WHERE type = 'index' AND tbl_name = 'rows' LIMIT 1")]
    .length > 0;

export const getMeta = (sql: SqlStorage, key: string): string | undefined => {
  const rows = [...sql.exec("SELECT value FROM meta WHERE key = ?", key)];
  return rows[0]?.value as string | undefined;
};

export const setMeta = (sql: SqlStorage, key: string, value: string): void => {
  sql.exec(
    "INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    key,
    value
  );
};

export const headSeq = (sql: SqlStorage, cache?: ChatLogCache): number => {
  if (cache?.headSeq !== undefined) return cache.headSeq;
  const maxRowSeq = Number(
    [...sql.exec("SELECT COALESCE(MAX(seq), 0) AS m FROM rows")][0]?.m ?? 0
  );
  const computed = Math.max(maxRowSeq, seqFloor(sql), Number(getMeta(sql, "headSeq") ?? "0"));
  if (cache) cache.headSeq = computed;
  return computed;
};

/** Rows with `seq <= seqFloor` are gone — covered by the checkpoint. A cursor
 * below the floor must load the checkpoint before requesting rows. */
export const seqFloor = (sql: SqlStorage): number => Number(getMeta(sql, "seqFloor") ?? "0");

type AppendOutcome =
  | { ok: true; seq: number; dup: boolean }
  | { ok: false; error: "too_large" | "empty" };

const loadBatchIds = (sql: SqlStorage, cache: ChatLogCache): Map<string, number> => {
  if (!cache.batchIds) {
    const map = new Map<string, number>();
    for (const raw of sql.exec("SELECT batch_id, seq FROM rows")) {
      map.set(raw.batch_id as string, raw.seq as number);
    }
    cache.batchIds = map;
  }
  return cache.batchIds;
};

export const existingBatchSeq = (
  sql: SqlStorage,
  batchId: string,
  cache?: ChatLogCache
): number | undefined => {
  if (cache) return loadBatchIds(sql, cache).get(batchId);
  return [...sql.exec("SELECT seq FROM rows WHERE batch_id = ?", batchId)][0]?.seq as
    | number
    | undefined;
};

/** Append one update row. In-memory `batch_id -> seq` dedupe (seeded lazily
 * from `rows`) dedupes reconnect re-pushes server-side with 0 index writes:
 * a replay acks the ORIGINAL seq and appends nothing (Loro re-import is a
 * no-op client-side, so duplicates are safe end-to-end — this keeps the log
 * tight). `headSeq` is derived from `max(MAX(rows.seq), seqFloor, meta.headSeq)`
 * across hibernation, so pushes incur 0 `meta:headSeq` writes (W3-2). */
export const appendRow = (
  sql: SqlStorage,
  device: string,
  batchId: string,
  bytes: Uint8Array,
  receivedAt: number,
  cache?: ChatLogCache
): AppendOutcome => {
  if (bytes.byteLength === 0) return { ok: false, error: "empty" };
  if (bytes.byteLength > MAX_ROW_BYTES) return { ok: false, error: "too_large" };
  const existing = existingBatchSeq(sql, batchId, cache);
  if (existing !== undefined) return { ok: true, seq: existing, dup: true };
  const seq = headSeq(sql, cache) + 1;
  sql.exec(
    "INSERT INTO rows (seq, device, batch_id, bytes, received_at) VALUES (?, ?, ?, ?, ?)",
    seq,
    device,
    batchId,
    bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength),
    receivedAt
  );
  if (cache) {
    cache.headSeq = seq;
    loadBatchIds(sql, cache).set(batchId, seq);
  }
  return { ok: true, seq, dup: false };
};

/** Rows `seq > after`, in order, optionally excluding one device's own writes
 * (the reconnect-after-offline-work path never re-downloads itself). */
export function* rowsAfter(
  sql: SqlStorage,
  after: number,
  excludeDevice?: string
): Generator<LogRow> {
  const cursor = excludeDevice
    ? sql.exec(
        "SELECT seq, device, batch_id, bytes FROM rows WHERE seq > ? AND device != ? ORDER BY seq",
        after,
        excludeDevice
      )
    : sql.exec("SELECT seq, device, batch_id, bytes FROM rows WHERE seq > ? ORDER BY seq", after);
  for (const raw of cursor) {
    yield {
      seq: raw.seq as number,
      device: raw.device as string,
      batchId: raw.batch_id as string,
      bytes: new Uint8Array(raw.bytes as ArrayBuffer)
    };
  }
}

type CheckpointOutcome =
  | { ok: true; seqFloor: number; pruned: number }
  | { ok: false; error: "floor_regression" | "ahead_of_head" | "empty" };

/** Commit a client-built checkpoint covering rows `seq <= seqCovered`.
 *
 * The guard is floor-monotonic — the dumb replacement for s2's VV-monotonic
 * R2 guard: a checkpoint may only move the floor forward, and may not claim
 * to cover rows that don't exist yet. Within those bounds the SERVER trusts
 * the payload blindly (owner-only rooms contain semantic garbage per-user;
 * the next checkpoint erases it). Rows covered by the checkpoint are deleted
 * in the same event — DO events are single-threaded and commit atomically,
 * so a crash never leaves the floor and the rows disagreeing. */
export const commitCheckpoint = (
  sql: SqlStorage,
  blobs: BlobStore,
  seqCovered: number,
  frontier: Uint8Array,
  bytes: Uint8Array,
  committedAt: number,
  cache?: ChatLogCache
): CheckpointOutcome => {
  if (bytes.byteLength === 0) return { ok: false, error: "empty" };
  if (seqCovered < seqFloor(sql)) return { ok: false, error: "floor_regression" };
  if (seqCovered > headSeq(sql, cache)) return { ok: false, error: "ahead_of_head" };
  blobs.put(CHECKPOINT_BLOB, bytes);
  blobs.put(FRONTIER_BLOB, frontier);
  const before = rowCount(sql);
  sql.exec("DELETE FROM rows WHERE seq <= ?", seqCovered);
  const after = rowCount(sql);
  const pruned = before - after;
  if (cache?.batchIds) {
    if (after === 0) {
      cache.batchIds.clear();
    } else {
      for (const [batchId, seq] of cache.batchIds) {
        if (seq <= seqCovered) cache.batchIds.delete(batchId);
      }
    }
  }
  // Lazily migrate legacy `rows` tables created with `UNIQUE(batch_id)` as
  // soon as a checkpoint empties the table (W3-2).
  if (after === 0 && !cache?.rowsIndexClean) {
    if (hasLegacyRowsIndex(sql)) {
      sql.exec("DROP TABLE rows");
      sql.exec(CREATE_ROWS_SQL);
    }
    if (cache) cache.rowsIndexClean = true;
  }
  setMeta(sql, "seqFloor", String(seqCovered));
  setMeta(sql, "checkpointSeq", String(seqCovered));
  setMeta(sql, "checkpointSize", String(bytes.byteLength));
  setMeta(sql, "checkpointAt", String(committedAt));
  return { ok: true, seqFloor: seqCovered, pruned };
};

const rowCount = (sql: SqlStorage): number =>
  [...sql.exec("SELECT COUNT(*) AS n FROM rows")][0]?.n as number;

interface LogStats {
  headSeq: number;
  seqFloor: number;
  rowCount: number;
  rowBytes: number;
  checkpointSeq: number;
  checkpointSize: number;
  checkpointAt: number;
}

/** The hello/stats surface — also what the host's checkpoint policy reads
 * (`rowBytes > 512KB || rowCount > 200` → post a checkpoint) and what the
 * fleet alert watches (unbounded growth is this design's failure mode). */
export const logStats = (sql: SqlStorage, cache?: ChatLogCache): LogStats => {
  const agg = [
    ...sql.exec("SELECT COUNT(*) AS n, COALESCE(SUM(LENGTH(bytes)), 0) AS b FROM rows")
  ][0]!;
  return {
    headSeq: headSeq(sql, cache),
    seqFloor: seqFloor(sql),
    rowCount: agg.n as number,
    rowBytes: agg.b as number,
    checkpointSeq: Number(getMeta(sql, "checkpointSeq") ?? "0"),
    checkpointSize: Number(getMeta(sql, "checkpointSize") ?? "0"),
    checkpointAt: Number(getMeta(sql, "checkpointAt") ?? "0")
  };
};
