/**
 * Deferred wipe of deleted chats' cloud data, run by the owner's RegistryRoom
 * (docs/design/cloud-delete.md).
 *
 * A `chats` row turning into a tombstone queues one `chat_wipes` entry
 * (`pending`, due after a grace period). A revive (an upsert newer than the
 * tombstone) cancels it. When it comes due and the row is still not live, the
 * room's alarm:
 *
 * 1. tombstones the chat's live child rows (`child.parentChatId`), each of
 *    which then queues its own wipe with a full grace period;
 * 2. wipes the chat's ChatRooms, `chat2/{id}` and `e2e1/{id}`
 *    (`wipeChatRooms`, Worker-internal; docs/design/e2e-chats.md §5.4) —
 *    re-checking the row inside `blockConcurrencyWhile`, so no push can
 *    revive it between the check and the wipe. The chat's key wraps live on
 *    its `chats` row (`e2e`), which the tombstone already cleared;
 * 3. deletes the chat's R2 objects (`deleteChatR2`: both rooms' backups, the
 *    retired s2 backup, the tool-output blobs) and its notification state,
 *    and records `wiped`. A room another user owns is left alone, with its
 *    backup.
 *
 * Failures back off (15 min, 1 h, 6 h, then daily) and give up as `failed`
 * after MAX_ATTEMPTS. Entries live in their own table, so the 30-day
 * tombstone GC (which deletes rows) never drops one; finished entries are
 * kept for FINISHED_RETAIN_MS so a re-pushed tombstone never repeats a wipe.
 *
 * Pure helpers are exported for chat-wipes.test.ts.
 */
import { CHAT_ROOM_PREFIXES, chatRoomId, deleteChatR2, wipeChatRooms, type ChatRoomPrefix } from "../chat/chat-wipe";
import type { Env } from "../env";
import { ID_RE } from "../identifiers";
import { encodeHlc, maxClock, type Op, type Row } from "./registry-core";

const MINUTE_MS = 60 * 1000;
const HOUR_MS = 60 * MINUTE_MS;
const DAY_MS = 24 * HOUR_MS;

/** Default time a tombstone must stay a tombstone before its chat's data is
 * wiped. Override with the `CHAT_WIPE_GRACE_MS` var. */
export const DEFAULT_WIPE_GRACE_MS = DAY_MS;
/** Attempts before an entry is left as `failed`. */
export const MAX_ATTEMPTS = 8;
/** Wipes per alarm. Each costs up to five subrequests (two ChatRooms, R2
 * list, R2 delete, its children's cascade is local); with the notification
 * flush's 32 this stays inside a 50-subrequest invocation. More due → next
 * alarm. */
export const WIPES_PER_ALARM = 3;
/** Finished entries (`wiped`, `skipped`, `failed`) are purged this long
 * after they finished — well past the 30-day tombstone GC, after which no
 * row is left to re-trigger them. */
export const FINISHED_RETAIN_MS = 90 * DAY_MS;
/** HLC device id of tombstones the Edge writes itself (child cascade). */
export const EDGE_HLC_DEVICE = "edge";

/** `CHAT_WIPE_GRACE_MS` when it is a non-negative integer, else the default. */
export const wipeGraceMs = (raw: string | undefined): number => {
  if (raw === undefined || !/^\d+$/.test(raw)) return DEFAULT_WIPE_GRACE_MS;
  return Number(raw);
};

/** Delay before retry number `attempts + 1` (attempts already failed ≥ 1). */
export const retryDelayMs = (attempts: number): number =>
  attempts <= 1 ? 15 * MINUTE_MS : attempts === 2 ? HOUR_MS : attempts === 3 ? 6 * HOUR_MS : DAY_MS;

/** What a `chats` row change means for its wipe entry. */
export const chatTransition = (before: Row | undefined, after: Row): "deleted" | "live" | undefined => {
  if (after.kind !== "chats") return undefined;
  if (after.deleted) return before === undefined || !before.deleted ? "deleted" : undefined;
  return before === undefined || before.deleted ? "live" : undefined;
};

const hlcMs = (hlc: string | undefined): number => (hlc === undefined ? 0 : Number(hlc.slice(0, 13)) || 0);

/** A delete clock newer than every clock on `rows`, so the Edge's tombstone
 * wins LWW over each of them (registry-core applyOp: strict `>`). */
export const cascadeHlc = (rows: (Row | undefined)[], now: number): string => {
  let ms = now;
  for (const row of rows) if (row) ms = Math.max(ms, hlcMs(maxClock(row)) + 1);
  return encodeHlc(ms, 0, EDGE_HLC_DEVICE);
};

type WipeState = "pending" | "wiped" | "skipped" | "failed";

interface WipeEntry {
  chatId: string;
  userId: string;
  state: WipeState;
  attempts: number;
  roomDone: boolean;
  roomOwner: string | null;
  /** Rooms whose backups are this user's to delete (not foreign). */
  rooms: ChatRoomPrefix[];
}

export interface WipeStats {
  pending: number;
  wiped: number;
  skipped: number;
  failed: number;
  nextDue: number | null;
}

interface Deps {
  loadRow: (kind: string, id: string) => Row | undefined;
  /** Apply Edge-minted ops through the room's normal batch path (seq,
   * broadcast, notifications, backup, and `observe` back into this class). */
  applyServerOps: (ops: Op[], userId: string) => void;
  forgetChat: (chatId: string) => void;
  getMeta: (key: string) => string | undefined;
  setMeta: (key: string, value: string) => void;
}

/** The stored `rooms` list; NULL or unreadable = every room. */
const parseRooms = (raw: unknown): ChatRoomPrefix[] => {
  if (typeof raw !== "string") return [...CHAT_ROOM_PREFIXES];
  try {
    const list = JSON.parse(raw) as unknown;
    if (Array.isArray(list)) return CHAT_ROOM_PREFIXES.filter((prefix) => list.includes(prefix));
  } catch {
    /* fall through */
  }
  return [...CHAT_ROOM_PREFIXES];
};

/** Ops per Edge-minted batch (the room's MAX_BATCH_OPS is 500). */
const CASCADE_BATCH_OPS = 400;

export class ChatWipes {
  /** Earliest pending due; `undefined` = not read yet. */
  private due?: number | null;
  /** Backfill already checked by this instance. */
  private backfilled = false;
  /** Test seams: the two outbound steps. */
  wipeRoom = (chatId: string, owner: string) => wipeChatRooms(this.env.CHAT_ROOMS, chatId, owner);
  deleteR2 = (chatId: string, userId: string, legacy: boolean, rooms: readonly ChatRoomPrefix[] = CHAT_ROOM_PREFIXES) =>
    deleteChatR2(this.env.BLOBS, {
      doIds: rooms.map((prefix) => chatRoomId(this.env.CHAT_ROOMS, chatId, prefix).toString()),
      chatId,
      userId,
      legacy
    });

  constructor(
    private readonly ctx: DurableObjectState,
    private readonly env: Env,
    private readonly deps: Deps
  ) {
    ctx.storage.sql.exec(
      "CREATE TABLE IF NOT EXISTS chat_wipes (chat_id TEXT PRIMARY KEY, user_id TEXT NOT NULL, state TEXT NOT NULL, del_hlc TEXT, queued_at INTEGER NOT NULL, due INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, room_done INTEGER NOT NULL DEFAULT 0, room_owner TEXT, done_at INTEGER, last_error TEXT)"
    );
    // `rooms`: JSON list of the room prefixes whose backups are this user's,
    // written with `room_done` (NULL = every room: entries from before
    // encrypted rooms existed). Added to tables created before it.
    const columns = [...ctx.storage.sql.exec("PRAGMA table_info(chat_wipes)")].map((raw) => raw.name as string);
    if (!columns.includes("rooms")) ctx.storage.sql.exec("ALTER TABLE chat_wipes ADD COLUMN rooms TEXT");
  }

  private get grace(): number {
    return wipeGraceMs(this.env.CHAT_WIPE_GRACE_MS);
  }

  private get enabled(): boolean {
    return this.env.CHAT_WIPE_DISABLED !== "true" && !!this.env.CHAT_ROOMS && !!this.env.BLOBS;
  }

  /** Row changes from one applied batch (`userId` = the room's user). */
  observe(changes: { before: Row | undefined; after: Row }[], userId: string): void {
    const sql = this.ctx.storage.sql;
    const now = Date.now();
    for (const { before, after } of changes) {
      const transition = chatTransition(before, after);
      if (transition === "deleted") {
        // OR IGNORE: a tombstone re-pushed onto a GC'd or reset row (no
        // `before`) must not repeat a finished wipe or move a pending one.
        const written = sql.exec(
          "INSERT OR IGNORE INTO chat_wipes (chat_id, user_id, state, del_hlc, queued_at, due) VALUES (?, ?, 'pending', ?, ?, ?)",
          after.id, userId, after.delHlc ?? null, now, now + this.grace
        ).rowsWritten;
        if (written > 0) this.due = undefined;
      } else if (transition === "live") {
        // Revived (or created over a GC'd tombstone): cancel. A later delete
        // queues a fresh wipe — the room may have been re-seeded since.
        if (sql.exec("DELETE FROM chat_wipes WHERE chat_id = ?", after.id).rowsWritten > 0) this.due = undefined;
      }
    }
  }

  /** Queue every `chats` tombstone that has no entry — the rows deleted
   * before this code shipped. Once per room (meta marker), from the first
   * authed request that names the user. */
  backfill(userId: string): boolean {
    if (this.backfilled) return false;
    this.backfilled = true;
    if (this.deps.getMeta("chatWipeBackfill") === "1") return false;
    const now = Date.now();
    const written = this.ctx.storage.sql.exec(
      "INSERT OR IGNORE INTO chat_wipes (chat_id, user_id, state, del_hlc, queued_at, due) SELECT id, ?, 'pending', del_hlc, ?, ? FROM rows WHERE kind = 'chats' AND deleted = 1",
      userId, now, now + this.grace
    ).rowsWritten;
    this.deps.setMeta("chatWipeBackfill", "1");
    if (written > 0) this.due = undefined;
    return written > 0;
  }

  /** Earliest instant the alarm has wipe work, if enabled. */
  nextDue(): number | undefined {
    if (!this.enabled) return undefined;
    if (this.due === undefined) {
      const raw = [...this.ctx.storage.sql.exec("SELECT MIN(due) AS due FROM chat_wipes WHERE state = 'pending'")][0]?.due;
      this.due = typeof raw === "number" ? raw : null;
    }
    return this.due ?? undefined;
  }

  /** Run up to WIPES_PER_ALARM due entries. */
  async run(): Promise<void> {
    if (!this.enabled) return;
    const now = Date.now();
    const due = [...this.ctx.storage.sql.exec(
      "SELECT chat_id, user_id, state, attempts, room_done, room_owner, rooms FROM chat_wipes WHERE state = 'pending' AND due <= ? ORDER BY due LIMIT ?",
      now, WIPES_PER_ALARM
    )].map((raw): WipeEntry => ({
      chatId: raw.chat_id as string,
      userId: raw.user_id as string,
      state: raw.state as WipeState,
      attempts: raw.attempts as number,
      roomDone: (raw.room_done as number) === 1,
      roomOwner: (raw.room_owner as string | null) ?? null,
      rooms: parseRooms(raw.rooms)
    }));
    for (const entry of due) await this.wipe(entry);
    this.due = undefined;
  }

  private live(chatId: string): boolean {
    const row = this.deps.loadRow("chats", chatId);
    return !!row && !row.deleted;
  }

  private finish(chatId: string, state: WipeState, error: string | null): void {
    this.ctx.storage.sql.exec(
      "UPDATE chat_wipes SET state = ?, done_at = ?, last_error = ? WHERE chat_id = ?",
      state, Date.now(), error, chatId
    );
  }

  private async wipe(entry: WipeEntry): Promise<void> {
    const sql = this.ctx.storage.sql;
    const { chatId, userId } = entry;
    if (this.live(chatId)) {
      sql.exec("DELETE FROM chat_wipes WHERE chat_id = ?", chatId);
      return;
    }
    this.cascade(chatId, userId);
    // Registry ids are wider than room ids: such a chat never had a room.
    if (!ID_RE.test(chatId)) {
      this.finish(chatId, "skipped", "not a room id");
      return;
    }
    try {
      let owner = entry.roomOwner;
      let rooms = entry.rooms;
      if (!entry.roomDone) {
        // Re-check and wipe as one step: no push can revive the row between.
        // The callback must not throw (that would reset the room).
        const outcome = await this.ctx.blockConcurrencyWhile(async () => {
          if (this.live(chatId)) return "revived" as const;
          try {
            return await this.wipeRoom(chatId, userId);
          } catch (err) {
            return { ok: false as const, foreign: false as const, error: String(err) };
          }
        });
        if (outcome === "revived") {
          sql.exec("DELETE FROM chat_wipes WHERE chat_id = ?", chatId);
          return;
        }
        if (!outcome.ok && outcome.foreign) {
          // Another user's room under the same id: theirs, not ours.
          this.finish(chatId, "skipped", "foreign room");
          return;
        }
        if (!outcome.ok) throw new Error(outcome.error);
        owner = outcome.owner;
        const foreign = outcome.foreign ?? [];
        rooms = CHAT_ROOM_PREFIXES.filter((prefix) => !foreign.includes(prefix));
        sql.exec(
          "UPDATE chat_wipes SET room_done = 1, room_owner = ?, rooms = ? WHERE chat_id = ?",
          owner, JSON.stringify(rooms), chatId
        );
      }
      // The retired s2 backup carries no user: only when the chat2 room was ours.
      await this.deleteR2(chatId, userId, owner === userId && rooms.includes("chat2"), rooms);
      this.deps.forgetChat(chatId);
      this.finish(chatId, "wiped", null);
    } catch (err) {
      const attempts = entry.attempts + 1;
      if (attempts >= MAX_ATTEMPTS) {
        sql.exec("UPDATE chat_wipes SET attempts = ? WHERE chat_id = ?", attempts, chatId);
        this.finish(chatId, "failed", String(err).slice(0, 500));
      } else {
        sql.exec(
          "UPDATE chat_wipes SET attempts = ?, due = ?, last_error = ? WHERE chat_id = ?",
          attempts, Date.now() + retryDelayMs(attempts), String(err).slice(0, 500), chatId
        );
      }
    }
  }

  /** Tombstone the deleted chat's live children (subagent chats and their
   * status rows). Their own entries then wait a full grace period. */
  private cascade(parentId: string, userId: string): void {
    const children = [...this.ctx.storage.sql.exec(
      "SELECT id FROM rows WHERE kind = 'chats' AND deleted = 0 AND json_extract(fields, '$.child.parentChatId') = ?",
      parentId
    )].map((raw) => raw.id as string);
    if (children.length === 0) return;
    const now = Date.now();
    const ops: Op[] = [];
    for (const id of children) {
      const chat = this.deps.loadRow("chats", id);
      const session = this.deps.loadRow("sessions", id);
      const hlc = cascadeHlc([chat, session], now);
      ops.push({ kind: "chats", id, op: "delete", hlc }, { kind: "sessions", id, op: "delete", hlc });
    }
    for (let i = 0; i < ops.length; i += CASCADE_BATCH_OPS) {
      this.deps.applyServerOps(ops.slice(i, i + CASCADE_BATCH_OPS), userId);
    }
  }

  /** Daily housekeeping: drop finished entries past retention. */
  gc(now: number): void {
    this.ctx.storage.sql.exec(
      "DELETE FROM chat_wipes WHERE state != 'pending' AND done_at < ?",
      now - FINISHED_RETAIN_MS
    );
  }

  /** Every entry's state by chat id (the orphan sweep's view). */
  states(): Record<string, string> {
    const out: Record<string, string> = {};
    for (const raw of this.ctx.storage.sql.exec("SELECT chat_id, state FROM chat_wipes")) {
      out[raw.chat_id as string] = raw.state as string;
    }
    return out;
  }

  stats(): WipeStats {
    const counts: Record<string, number> = {};
    for (const raw of this.ctx.storage.sql.exec("SELECT state, COUNT(*) AS n FROM chat_wipes GROUP BY state")) {
      counts[raw.state as string] = raw.n as number;
    }
    return {
      pending: counts.pending ?? 0,
      wiped: counts.wiped ?? 0,
      skipped: counts.skipped ?? 0,
      failed: counts.failed ?? 0,
      nextDue: this.nextDue() ?? null
    };
  }
}
