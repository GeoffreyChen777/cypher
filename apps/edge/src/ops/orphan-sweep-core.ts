/**
 * Orphan sweep, pure part (docs/operations/orphan-sweep.md,
 * docs/design/cloud-delete.md §5): request parsing, cursors, report keys, the
 * per-owner chat view and the classification of one candidate. No I/O here;
 * ops/orphan-sweep.ts does the calls. Tested in orphan-sweep-core.test.ts.
 *
 * Safety rule: a candidate is `orphan` only when its owner is known, every
 * registry room of that owner was read, none of them has the chat live or
 * waiting for its deferred wipe, no row of theirs of another room-owning kind
 * owns it (registry/room-owners.ts: a memory store, its archive), and the
 * data has been idle for the idle window. Everything else is `live`,
 * `pending-wipe` or `unverified`, and only `orphan` is ever deleted.
 */
import { ID_RE } from "../identifiers";

export const FAMILIES = ["legacy", "tool-blobs", "chat2"] as const;
export type Family = (typeof FAMILIES)[number];
export type Mode = "dry-run" | "delete";
export type Category = "orphan" | "pending-wipe" | "unverified" | "live";

/** Why a candidate is `unverified` (never deleted). */
export type UnverifiedReason =
  | "probe-error"
  | "no-owner"
  | "orgs-error"
  | "no-orgs"
  | "registry-error"
  | "registry-reset"
  | "recent-activity"
  | "malformed-key"
  | "no-chat2-room"
  | "unknown-shape"
  | "owner-changed";

export const DEFAULT_MIN_IDLE_DAYS = 30;
/** Below this the idle guard would race ordinary offline stretches. */
export const MIN_MIN_IDLE_DAYS = 1;
export const MAX_MIN_IDLE_DAYS = 365;
export const DAY_MS = 24 * 60 * 60 * 1000;

/** Candidates per call, by family: R2 objects for `tool-blobs`, ChatRoom
 * ids for `chat2`, chat id prefixes for `legacy`. */
export const DEFAULT_LIMIT: Record<Family, number> = { legacy: 25, "tool-blobs": 200, chat2: 25 };
export const MAX_LIMIT: Record<Family, number> = { legacy: 100, "tool-blobs": 1000, chat2: 100 };
/** A delete call refuses a dry-run page older than this. */
export const MAX_REPORT_AGE_MS = 7 * DAY_MS;
/** Subrequests one call may spend before it stops and hands back a cursor
 * (Workers Paid allows 1000 per invocation; the rest is headroom). */
export const SUBREQUEST_BUDGET = 500;
/** Worst case for one candidate: WorkOS pages, TrustRoom, a few registries,
 * an R2 head, the probe, a wipe and an R2 delete. Not started below this. */
export const CANDIDATE_RESERVE = 25;
/** The secret must be at least this long, or the endpoint stays off. */
export const MIN_SECRET_LENGTH = 32;

export const REPORT_PREFIX = "ops/orphan-sweep/";
export const RUN_ID_RE = /^\d{4}-\d{2}-\d{2}-[0-9a-f]{8}$/;
const DO_ID_RE = /^[0-9a-f]{64}$/;

/** `"delete"` exactly; anything else — missing, misspelt, another type — is
 * a dry run. */
export const parseMode = (raw: unknown): Mode => (raw === "delete" ? "delete" : "dry-run");

export const parseFamily = (raw: unknown): Family | undefined =>
  typeof raw === "string" && (FAMILIES as readonly string[]).includes(raw) ? (raw as Family) : undefined;

export const parseLimit = (family: Family, raw: unknown): number => {
  if (typeof raw !== "number" || !Number.isInteger(raw) || raw < 1) return DEFAULT_LIMIT[family];
  return Math.min(raw, MAX_LIMIT[family]);
};

export const parseMinIdleDays = (raw: unknown): number => {
  if (typeof raw !== "number" || !Number.isFinite(raw)) return DEFAULT_MIN_IDLE_DAYS;
  return Math.min(MAX_MIN_IDLE_DAYS, Math.max(MIN_MIN_IDLE_DAYS, raw));
};

/** Operator-supplied ChatRoom ids (`chat2` from the Cloudflare API listing):
 * 64-hex only, de-duplicated, at most `limit`. `undefined` = none given. */
export const parseIds = (raw: unknown, limit: number): string[] | undefined => {
  if (!Array.isArray(raw)) return undefined;
  const ids = [...new Set(raw.filter((id): id is string => typeof id === "string" && DO_ID_RE.test(id)))];
  return ids.slice(0, limit);
};

export interface Cursor {
  /** Last key (or prefix) fully processed; listing resumes after it. */
  after: string;
  /** Next report page number of this run and family. */
  page: number;
}

export const encodeCursor = (cursor: Cursor): string => btoa(JSON.stringify(cursor));

/** Malformed or absent = start from the beginning, page 0. */
export const decodeCursor = (raw: unknown): Cursor => {
  if (typeof raw !== "string" || raw === "") return { after: "", page: 0 };
  try {
    const value = JSON.parse(atob(raw)) as Partial<Cursor>;
    const page = typeof value.page === "number" && Number.isInteger(value.page) && value.page >= 0 ? value.page : 0;
    return { after: typeof value.after === "string" ? value.after : "", page };
  } catch {
    return { after: "", page: 0 };
  }
};

export const newRunId = (now: number, random: Uint8Array): string => {
  const date = new Date(now).toISOString().slice(0, 10);
  const hex = [...random.slice(0, 4)].map((b) => b.toString(16).padStart(2, "0")).join("");
  return `${date}-${hex}`;
};

export const reportKey = (runId: string, family: Family, page: number, suffix = ""): string =>
  `${REPORT_PREFIX}${runId}/${family}/${String(page).padStart(5, "0")}${suffix}.json`;

/** Parse a report key back (`undefined` for keys of another shape). */
export const parseReportKey = (key: string): { runId: string; family: Family; page: number; kind: "scan" | "delete" } | undefined => {
  const match = /^ops\/orphan-sweep\/([^/]+)\/([^/]+)\/(\d{5})(\.delete(?:-\d+)?)?\.json$/.exec(key);
  if (!match) return undefined;
  const family = parseFamily(match[2]);
  if (!family || !RUN_ID_RE.test(match[1]!)) return undefined;
  return { runId: match[1]!, family, page: Number(match[3]), kind: match[4] ? "delete" : "scan" };
};

/** `blob/{userId}/{chatId}/{partId…}` → its owner and chat. */
export const parseToolBlobKey = (key: string): { userId: string; chatId: string; prefix: string } | undefined => {
  const parts = key.split("/");
  if (parts.length < 4 || parts[0] !== "blob") return undefined;
  const [, userId, chatId] = parts as [string, string, string];
  if (userId === "" || !ID_RE.test(chatId) || parts.slice(3).join("/") === "") return undefined;
  return { userId, chatId, prefix: `blob/${userId}/${chatId}/` };
};

/** `backup/chat2/{doId}/latest.json` → the ChatRoom DO id. */
export const parseChat2BackupKey = (key: string): string | undefined => {
  const match = /^backup\/chat2\/([0-9a-f]{64})\/latest\.json$/.exec(key);
  return match?.[1];
};

/** The two `backup/` sub-prefixes that are not retired per-chat backups. A
 * chat literally named `chat2` or `registry` is indistinguishable from them
 * and is left alone. */
export const NON_LEGACY_BACKUP_PREFIXES = new Set(["backup/chat2/", "backup/registry/"]);

/** `backup/{chatId}/` → the chat id, when it can be one. */
export const parseLegacyPrefix = (prefix: string): string | undefined => {
  if (NON_LEGACY_BACKUP_PREFIXES.has(prefix)) return undefined;
  const match = /^backup\/([^/]+)\/$/.exec(prefix);
  return match && ID_RE.test(match[1]!) ? match[1] : undefined;
};

/** `startAfter` that skips everything under a delimited prefix: U+FFFF sorts
 * after every key byte sequence a chat id can be followed by. */
export const afterPrefix = (prefix: string): string => `${prefix}\uffff`;

/** One registry room's answer to `GET /internal/chats`. */
export interface RegistryChats {
  seq: number;
  rowCount: number;
  live: string[];
  deleted: string[];
  wipes: Record<string, string>;
  /** The room already ran its one-time backfill (`chatWipeBackfill`). */
  backfilled?: boolean;
  /** Doc ids owned by rows of the other room-owning kinds (`kept` in
   * registry/room-owners.ts), live or tombstoned, by kind. */
  rooms?: Record<string, string[]>;
}

/** Everything one owner's registries say about their chats. */
export interface OwnerChats {
  orgs: string[];
  live: Set<string>;
  deleted: Set<string>;
  /** chat id → `chat_wipes` state (pending, wiped, skipped, failed). */
  wipes: Map<string, string>;
  /** Tombstones with no wipe entry in a room whose one-time backfill has not
   * run yet: that backfill will queue them. */
  unqueued: Set<string>;
  /** Registries (by org) holding such tombstones. */
  unqueuedOrgs: string[];
  /** doc id → the kind of the non-chat row that owns its rooms. Never
   * deleted by the sweep, whatever the row's state. */
  kept: Map<string, string>;
}

export const mergeRegistries = (views: { org: string; chats: RegistryChats }[]): OwnerChats => {
  const out: OwnerChats = {
    orgs: [], live: new Set(), deleted: new Set(), wipes: new Map(), unqueued: new Set(), unqueuedOrgs: [], kept: new Map()
  };
  for (const { org, chats } of views) {
    out.orgs.push(org);
    for (const [kind, ids] of Object.entries(chats.rooms ?? {})) {
      for (const id of ids) if (!out.kept.has(id)) out.kept.set(id, kind);
    }
    for (const id of chats.live) out.live.add(id);
    for (const id of chats.deleted) out.deleted.add(id);
    for (const [id, state] of Object.entries(chats.wipes)) {
      // `pending` in any registry wins: the deferred wipe still owns it.
      if (state === "pending" || !out.wipes.has(id)) out.wipes.set(id, state);
    }
    // After its backfill a room queues every new tombstone as it lands, so a
    // tombstone without an entry there is one whose wipe finished and was
    // purged (90 days): nothing will queue it again.
    if (chats.backfilled !== true) {
      const unqueued = chats.deleted.filter((id) => chats.wipes[id] === undefined);
      for (const id of unqueued) out.unqueued.add(id);
      if (unqueued.length > 0) out.unqueuedOrgs.push(org);
    }
  }
  return out;
};

/** The status of one chat id under its owner's registries. */
export type ChatStatus = "live" | "pending-wipe" | "gone";

export const chatStatus = (owner: OwnerChats, chatId: string): ChatStatus => {
  // A memory store's (or another kept kind's) room: nothing here deletes it.
  if (owner.kept.has(chatId)) return "live";
  if (owner.live.has(chatId)) return "live";
  if (owner.wipes.get(chatId) === "pending") return "pending-wipe";
  // A tombstone the room's pending backfill will queue (its next authed
  // request, or the sweep's delete pass).
  if (owner.unqueued.has(chatId)) return "pending-wipe";
  // Absent everywhere (tombstone GC'd), or tombstoned with a finished wipe
  // (the room was re-created by a straggler since): nobody's.
  return "gone";
};

/** Every doc id the owner's registries know of (for DO id matching): their
 * chats and the docs of every other room-owning row. */
export const knownDocIds = (owner: OwnerChats): Set<string> =>
  new Set([...owner.live, ...owner.deleted, ...owner.wipes.keys(), ...owner.kept.keys()]);

export interface Verdict {
  category: Category;
  reason?: UnverifiedReason;
  /** The doc id: a chat's, or a kept room's. */
  chatId?: string;
  /** Set when the doc belongs to a non-chat row (`memoryStores`). */
  roomKind?: string;
}

/** Classify a candidate whose doc id is known (tool blobs, legacy). */
export const classifyChat = (owner: OwnerChats, chatId: string, idle: boolean): Verdict => {
  const roomKind = owner.kept.get(chatId);
  if (roomKind !== undefined) return { category: "live", chatId, roomKind };
  const status = chatStatus(owner, chatId);
  if (status === "live") return { category: "live", chatId };
  if (status === "pending-wipe") return { category: "pending-wipe", chatId };
  return idle ? { category: "orphan", chatId } : { category: "unverified", reason: "recent-activity", chatId };
};

/** Classify a ChatRoom by DO id: `chatIdOf` maps the owner's known doc ids
 * through the route's `idFromName`. No match = no chat or other room-owning
 * row of the owner's uses this room. */
export const classifyRoom = (owner: OwnerChats, doId: string, chatIdOf: Map<string, string>, idle: boolean): Verdict => {
  const chatId = chatIdOf.get(doId);
  if (chatId !== undefined) return classifyChat(owner, chatId, idle);
  return idle ? { category: "orphan" } : { category: "unverified", reason: "recent-activity" };
};

/** Idle: no socket, and nothing newer than `now - minIdleDays`. */
export const idleCutoff = (now: number, minIdleDays: number): number => now - Math.round(minIdleDays * DAY_MS);

/** `reg1/{org}/{user}` names of `userId` → their org ids. */
export const orgsFromSubscribers = (rooms: string[], userId: string): string[] => {
  const orgs: string[] = [];
  for (const room of rooms) {
    const match = /^reg1\/([^/]+)\/([^/]+)$/.exec(room);
    if (match && match[2] === userId && ID_RE.test(match[1]!)) orgs.push(match[1]!);
  }
  return orgs;
};

/** Constant-time comparison of two strings (via their SHA-256 digests, so
 * neither length nor content leaks through timing). */
export const secretMatches = async (given: string, expected: string): Promise<boolean> => {
  const encoder = new TextEncoder();
  const [a, b] = await Promise.all([
    crypto.subtle.digest("SHA-256", encoder.encode(given)),
    crypto.subtle.digest("SHA-256", encoder.encode(expected))
  ]);
  const x = new Uint8Array(a);
  const y = new Uint8Array(b);
  let diff = 0;
  for (let i = 0; i < x.length; i++) diff |= x[i]! ^ y[i]!;
  return diff === 0;
};

/** Counts and bytes per category for one report page. */
export interface Tally {
  count: number;
  /** Durable Object stored bytes (ChatRoom SQLite). */
  doBytes: number;
  /** R2 object bytes. */
  r2Bytes: number;
  r2Keys: number;
}

export const emptyTally = (): Tally => ({ count: 0, doBytes: 0, r2Bytes: 0, r2Keys: 0 });

export type Tallies = Record<Category, Tally>;
export const emptyTallies = (): Tallies => ({
  orphan: emptyTally(), "pending-wipe": emptyTally(), unverified: emptyTally(), live: emptyTally()
});

export const addTally = (into: Tally, add: Partial<Tally>): void => {
  into.count += add.count ?? 1;
  into.doBytes += add.doBytes ?? 0;
  into.r2Bytes += add.r2Bytes ?? 0;
  into.r2Keys += add.r2Keys ?? 0;
};

/** Sum the scan pages of one run, per family. */
export const aggregate = (pages: { family: Family; counts: Tallies; reasons: Record<string, number> }[]) => {
  const out: Partial<Record<Family, { pages: number; counts: Tallies; reasons: Record<string, number> }>> = {};
  for (const page of pages) {
    const slot = (out[page.family] ??= { pages: 0, counts: emptyTallies(), reasons: {} });
    slot.pages += 1;
    for (const category of Object.keys(slot.counts) as Category[]) {
      const add = page.counts[category];
      if (add) addTally(slot.counts[category], add);
    }
    for (const [reason, n] of Object.entries(page.reasons)) slot.reasons[reason] = (slot.reasons[reason] ?? 0) + n;
  }
  return out;
};
