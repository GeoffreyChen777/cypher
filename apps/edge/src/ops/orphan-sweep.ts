/**
 * Orphan sweep (docs/operations/orphan-sweep.md, docs/design/cloud-delete.md
 * §5): finds the cloud data of chats nobody has any more — ChatRooms and R2
 * objects of chats deleted before the deferred wipe existed, rooms re-created
 * by stragglers, rooms with no row anywhere — and, in delete mode, removes it.
 *
 * Enumeration is per candidate, never a set difference against a global
 * list (the Edge has no index of users):
 *
 * - candidates come from R2 listings (`backup/chat2/{doId}/`, `blob/…`,
 *   `backup/{chatId}/`) or from ChatRoom ids the operator passes (the
 *   Cloudflare API's object listing, scripts/ops/orphan-sweep.py);
 * - each candidate's owner comes from the data itself: the ChatRoom's
 *   `meta.owner`, or the user segment of a `blob/` key;
 * - the owner's registry rooms are `reg1/{org}/{owner}` for every org the
 *   owner has (WorkOS memberships of any status ∪ the owner's TrustRoom
 *   subscribers), each asked for its live/tombstoned chats and wipe states,
 *   and for the docs its other room-owning rows own (registry/room-owners.ts:
 *   memory stores and their archives), which are never deleted.
 *
 * A candidate is deleted only when all of that succeeded, no registry has the
 * chat live or waiting for its wipe, no other registry row owns it, and it
 * has been idle for the idle window
 * (orphan-sweep-core.ts). Delete mode acts only on the orphans a dry-run page
 * listed, re-verifying each one first; the ChatRoom re-checks the idle window
 * itself inside the wipe.
 */
import {
  CHAT_ROOM_PREFIXES,
  chatR2Keys,
  chatRoomId,
  deleteChatR2,
  probeChatRoom,
  wipeChatRoom,
  type ChatRoomProbe
} from "../chat/chat-wipe";
import { json, type Env } from "../env";
import { ID_RE } from "../identifiers";
import {
  addTally,
  afterPrefix,
  aggregate,
  CANDIDATE_RESERVE,
  classifyChat,
  classifyRoom,
  decodeCursor,
  emptyTallies,
  encodeCursor,
  idleCutoff,
  knownDocIds,
  MAX_REPORT_AGE_MS,
  mergeRegistries,
  newRunId,
  orgsFromSubscribers,
  parseChat2BackupKey,
  parseFamily,
  parseIds,
  parseLegacyPrefix,
  parseLimit,
  parseMinIdleDays,
  parseMode,
  parseReportKey,
  parseToolBlobKey,
  REPORT_PREFIX,
  reportKey,
  RUN_ID_RE,
  SUBREQUEST_BUDGET,
  NON_LEGACY_BACKUP_PREFIXES,
  type Category,
  type Family,
  type OwnerChats,
  type RegistryChats,
  type Tallies,
  type UnverifiedReason,
  type Verdict
} from "./orphan-sweep-core";

/** Subrequests spent by one call. */
export class Budget {
  used = 0;
  constructor(private readonly cap = SUBREQUEST_BUDGET) {}
  spend(n = 1): void {
    this.used += n;
  }
  get low(): boolean {
    return this.used + CANDIDATE_RESERVE > this.cap;
  }
}

/** Org ids a user has registry rooms under. Throws when it cannot tell. */
export type OrgSource = (userId: string, budget: Budget) => Promise<string[]>;

export interface SweepDeps {
  orgSources: OrgSource[];
  now: () => number;
  /** Subrequests per call (default SUBREQUEST_BUDGET). */
  subrequestBudget?: number;
}

const WORKOS_API = "https://api.workos.com";
const WORKOS_MAX_PAGES = 5;

/** Every WorkOS organization membership of the user, of any status: a
 * deactivated membership still has its registry room. */
export const workosOrgs = (env: Env): OrgSource => async (userId, budget) => {
  if (!env.WORKOS_API_KEY) throw new Error("WORKOS_API_KEY unset");
  const orgs: string[] = [];
  let after: string | undefined;
  for (let page = 0; page < WORKOS_MAX_PAGES; page++) {
    const params = new URLSearchParams({ user_id: userId, statuses: "active,inactive,pending", limit: "100" });
    if (after) params.set("after", after);
    budget.spend();
    const response = await fetch(`${WORKOS_API}/user_management/organization_memberships?${params}`, {
      headers: { authorization: `Bearer ${env.WORKOS_API_KEY}` }
    });
    if (!response.ok) throw new Error(`workos status ${response.status}`);
    const body = (await response.json()) as {
      data?: { organization_id?: unknown }[];
      list_metadata?: { after?: unknown };
    };
    for (const membership of body.data ?? []) {
      if (typeof membership.organization_id === "string") orgs.push(membership.organization_id);
    }
    after = typeof body.list_metadata?.after === "string" ? body.list_metadata.after : undefined;
    if (!after) return orgs;
  }
  throw new Error("too many memberships");
};

/** Registry rooms that subscribed to the user's TrustRoom (T1): covers an org
 * the user has since left, if its registry ever served a trust-capable client. */
export const trustOrgs = (env: Env): OrgSource => async (userId, budget) => {
  const ns = env.TRUST_ROOMS;
  if (!ns) return [];
  budget.spend();
  const response = await ns.get(ns.idFromName(`t1/${userId}`)).fetch("https://trust/internal/subscribers");
  if (!response.ok) throw new Error(`trust status ${response.status}`);
  const body = (await response.json()) as { rooms?: unknown };
  const rooms = Array.isArray(body.rooms) ? body.rooms.filter((r): r is string => typeof r === "string") : [];
  return orgsFromSubscribers(rooms, userId);
};

export const defaultDeps = (env: Env): SweepDeps => ({
  orgSources: [workosOrgs(env), trustOrgs(env)],
  now: () => Date.now()
});

type OwnerResult =
  | { ok: true; chats: OwnerChats; chatIdOf: () => Map<string, string> }
  | { ok: false; reason: UnverifiedReason; detail?: string };

/** Resolves owners to their registries' view; cached per call in dry runs,
 * fresh for every candidate in delete mode. */
class Owners {
  private readonly cache = new Map<string, Promise<OwnerResult>>();
  constructor(
    private readonly env: Env,
    private readonly deps: SweepDeps,
    private readonly budget: Budget,
    private readonly cached: boolean
  ) {}

  resolve(userId: string): Promise<OwnerResult> {
    if (!this.cached) return this.load(userId);
    let hit = this.cache.get(userId);
    if (!hit) {
      hit = this.load(userId);
      this.cache.set(userId, hit);
    }
    return hit;
  }

  private async load(userId: string): Promise<OwnerResult> {
    const orgs = new Set<string>();
    for (const source of this.deps.orgSources) {
      try {
        for (const org of await source(userId, this.budget)) if (ID_RE.test(org)) orgs.add(org);
      } catch (err) {
        return { ok: false, reason: "orgs-error", detail: String(err).slice(0, 200) };
      }
    }
    if (orgs.size === 0) return { ok: false, reason: "no-orgs" };
    const ns = this.env.REGISTRY_ROOMS;
    const views: { org: string; chats: RegistryChats }[] = [];
    for (const org of [...orgs].sort()) {
      const id = ns.idFromName(`reg1/${org}/${userId}`);
      let chats: RegistryChats;
      try {
        this.budget.spend();
        const response = await ns.get(id).fetch("https://registry/internal/chats");
        if (!response.ok) return { ok: false, reason: "registry-error", detail: `${org}: status ${response.status}` };
        chats = (await response.json()) as RegistryChats;
      } catch (err) {
        return { ok: false, reason: "registry-error", detail: `${org}: ${String(err).slice(0, 200)}` };
      }
      if (chats.rowCount === 0) {
        // Empty: never used — or `/reset` and not yet re-seeded. A backup
        // means it once held rows: its chats may come back, so don't judge.
        this.budget.spend();
        if ((await this.env.BLOBS.head(`backup/registry/${id.toString()}/latest.json`)) !== null) {
          return { ok: false, reason: "registry-reset", detail: org };
        }
      }
      views.push({ org, chats });
    }
    const chats = mergeRegistries(views);
    let map: Map<string, string> | undefined;
    const chatIdOf = () => {
      if (!map) {
        map = new Map();
        for (const docId of knownDocIds(chats)) {
          // Both rooms of a doc (docs/design/e2e-chats.md §5.4): its plaintext
          // room or stub and its encrypted room are ChatRooms in this
          // namespace — a chat's, and a memory store's alike.
          if (!ID_RE.test(docId)) continue;
          for (const prefix of CHAT_ROOM_PREFIXES) map.set(chatRoomId(this.env.CHAT_ROOMS, docId, prefix).toString(), docId);
        }
      }
      return map;
    };
    return { ok: true, chats, chatIdOf };
  }
}

/** One classified candidate, as it appears in a report. */
export interface Entry {
  category: Category;
  reason?: UnverifiedReason | string;
  /** chat2: ChatRoom DO id; tool-blobs: `blob/{user}/{chat}/`; legacy: chat id. */
  id: string;
  owner?: string | null;
  /** The doc id: a chat's, or (with `roomKind`) another row's doc. */
  chatId?: string;
  /** The kind of the non-chat row owning the doc (`memoryStores`). */
  roomKind?: string;
  doBytes: number;
  r2Bytes: number;
  /** R2 keys this candidate owns; only orphans list them in full. */
  keys?: string[];
  r2Keys: number;
  lastActivityAt?: number;
  /** The ChatRoom had an alarm armed (the wipe deletes it). */
  alarm?: boolean;
  detail?: string;
}

export interface ScanPage {
  version: 1;
  kind: "scan";
  runId: string;
  family: Family;
  page: number;
  at: number;
  minIdleDays: number;
  source: "r2" | "ids";
  cursorIn: string | null;
  cursorOut: string | null;
  done: boolean;
  counts: Tallies;
  reasons: Record<string, number>;
  orphans: Entry[];
  pendingWipe: Entry[];
  unverified: Entry[];
  liveSample: Entry[];
  /** Registries holding tombstones with no wipe entry: delete mode asks them
   * to backfill (the deferred wipe then handles those chats). */
  backfill: { userId: string; orgs: string[] }[];
  /** chat2 ids passed by the operator that this call did not reach. */
  remaining?: string[];
  subrequests: number;
}

const LIVE_SAMPLE = 5;

class PageBuilder {
  readonly counts = emptyTallies();
  readonly reasons: Record<string, number> = {};
  readonly orphans: Entry[] = [];
  readonly pendingWipe: Entry[] = [];
  readonly unverified: Entry[] = [];
  readonly liveSample: Entry[] = [];
  private readonly backfill = new Map<string, Set<string>>();

  add(entry: Entry): void {
    addTally(this.counts[entry.category], { doBytes: entry.doBytes, r2Bytes: entry.r2Bytes, r2Keys: entry.r2Keys });
    if (entry.category === "orphan") this.orphans.push(entry);
    else if (entry.category === "pending-wipe") this.pendingWipe.push(entry);
    else if (entry.category === "unverified") {
      this.unverified.push(entry);
      const reason = entry.reason ?? "unknown";
      this.reasons[reason] = (this.reasons[reason] ?? 0) + 1;
    } else if (this.liveSample.length < LIVE_SAMPLE) this.liveSample.push(entry);
  }

  noteBackfill(userId: string, orgs: string[]): void {
    if (orgs.length === 0) return;
    const set = this.backfill.get(userId) ?? new Set<string>();
    for (const org of orgs) set.add(org);
    this.backfill.set(userId, set);
  }

  backfills(): { userId: string; orgs: string[] }[] {
    return [...this.backfill].map(([userId, orgs]) => ({ userId, orgs: [...orgs].sort() }));
  }
}

const unverified = (base: Omit<Entry, "category">, reason: UnverifiedReason, detail?: string): Entry =>
  ({ ...base, category: "unverified", reason, ...(detail ? { detail } : {}) });

const fromVerdict = (base: Omit<Entry, "category">, verdict: Verdict): Entry => ({
  ...base,
  category: verdict.category,
  ...(verdict.reason ? { reason: verdict.reason } : {}),
  ...(verdict.chatId ? { chatId: verdict.chatId } : {}),
  ...(verdict.roomKind ? { roomKind: verdict.roomKind } : {})
});

interface Ctx {
  env: Env;
  budget: Budget;
  owners: Owners;
  cutoff: number;
}

const safeProbe = async (ctx: Ctx, id: DurableObjectId): Promise<ChatRoomProbe | string> => {
  try {
    ctx.budget.spend();
    return await probeChatRoom(ctx.env.CHAT_ROOMS, id);
  } catch (err) {
    return String(err).slice(0, 200);
  }
};

// ── chat2: ChatRooms by DO id, with their nightly backups ────────────────────

interface Backup {
  size: number;
  uploaded: number;
}

const headBackup = async (ctx: Ctx, key: string): Promise<Backup | null> => {
  ctx.budget.spend();
  const object = await ctx.env.BLOBS.head(key);
  return object ? { size: object.size, uploaded: object.uploaded.getTime() } : null;
};

async function judgeRoom(ctx: Ctx, doId: string, backup: Backup | null): Promise<{ entry: Entry; owner?: OwnerChats }> {
  const backupKey = chatR2Keys.backup(doId);
  const r2 = backup ? { r2Bytes: backup.size, r2Keys: 1 } : { r2Bytes: 0, r2Keys: 0 };
  const probe = await safeProbe(ctx, ctx.env.CHAT_ROOMS.idFromString(doId));
  if (typeof probe === "string") return { entry: unverified({ id: doId, doBytes: 0, ...r2 }, "probe-error", probe) };
  const base: Omit<Entry, "category"> = {
    id: doId,
    owner: probe.owner,
    doBytes: probe.databaseSize,
    ...r2,
    lastActivityAt: Math.max(probe.lastActivityAt, backup?.uploaded ?? 0),
    alarm: probe.alarm !== null
  };
  if (probe.owner === null) return { entry: unverified(base, "no-owner") };
  const owner = await ctx.owners.resolve(probe.owner);
  if (!owner.ok) return { entry: unverified(base, owner.reason, owner.detail) };
  const idle = probe.sockets === 0 && base.lastActivityAt! < ctx.cutoff;
  const entry = fromVerdict(base, classifyRoom(owner.chats, doId, owner.chatIdOf(), idle));
  if (entry.category === "orphan" && backup) entry.keys = [backupKey];
  return { entry, owner: owner.chats };
}

async function scanChat2(ctx: Ctx, page: PageBuilder, after: string, limit: number, ids: string[] | undefined) {
  if (ids) {
    const remaining = [...ids];
    while (remaining.length > 0 && !ctx.budget.low) {
      const doId = remaining.shift()!;
      const { entry, owner } = await judgeRoom(ctx, doId, await headBackup(ctx, chatR2Keys.backup(doId)));
      page.add(entry);
      if (entry.category === "pending-wipe" && owner) page.noteBackfill(entry.owner!, owner.unqueuedOrgs);
    }
    return { after: "", done: remaining.length === 0, remaining };
  }
  ctx.budget.spend();
  const list = await ctx.env.BLOBS.list({ prefix: "backup/chat2/", limit, ...(after ? { startAfter: after } : {}) });
  let last = after;
  for (const object of list.objects) {
    if (ctx.budget.low) return { after: last, done: false };
    const doId = parseChat2BackupKey(object.key);
    if (doId === undefined) {
      page.add(unverified({ id: object.key, doBytes: 0, r2Bytes: object.size, r2Keys: 1 }, "malformed-key"));
    } else {
      const { entry, owner } = await judgeRoom(ctx, doId, { size: object.size, uploaded: object.uploaded.getTime() });
      page.add(entry);
      if (entry.category === "pending-wipe" && owner) page.noteBackfill(entry.owner!, owner.unqueuedOrgs);
    }
    last = object.key;
  }
  return { after: last, done: !list.truncated };
}

// ── tool-blobs: blob/{userId}/{chatId}/… ─────────────────────────────────────

async function scanToolBlobs(ctx: Ctx, page: PageBuilder, after: string, limit: number) {
  ctx.budget.spend();
  const list = await ctx.env.BLOBS.list({ prefix: "blob/", limit, ...(after ? { startAfter: after } : {}) });
  // Consecutive keys of one chat form a group; a group cut by the page
  // boundary continues as its own group on the next page.
  const groups: { prefix: string; userId: string; chatId: string; objects: R2Object[] }[] = [];
  const malformed: R2Object[] = [];
  for (const object of list.objects) {
    const parsed = parseToolBlobKey(object.key);
    if (!parsed) {
      malformed.push(object);
      continue;
    }
    const tail = groups[groups.length - 1];
    if (tail && tail.prefix === parsed.prefix) tail.objects.push(object);
    else groups.push({ ...parsed, objects: [object] });
  }
  for (const object of malformed) {
    page.add(unverified({ id: object.key, doBytes: 0, r2Bytes: object.size, r2Keys: 1 }, "malformed-key"));
  }
  let last = after;
  for (const group of groups) {
    if (ctx.budget.low) {
      // Malformed keys of this page may sort after `last`: they get counted
      // again on the resumed page. Counts only; they are never deleted.
      return { after: last, done: false };
    }
    const keys = group.objects.map((o) => o.key);
    const base: Omit<Entry, "category"> = {
      id: group.prefix,
      owner: group.userId,
      chatId: group.chatId,
      doBytes: 0,
      r2Bytes: group.objects.reduce((n, o) => n + o.size, 0),
      r2Keys: keys.length,
      lastActivityAt: Math.max(...group.objects.map((o) => o.uploaded.getTime()))
    };
    const owner = await ctx.owners.resolve(group.userId);
    if (!owner.ok) page.add(unverified(base, owner.reason, owner.detail));
    else {
      const entry = fromVerdict(base, classifyChat(owner.chats, group.chatId, base.lastActivityAt! < ctx.cutoff));
      if (entry.category === "orphan") entry.keys = keys;
      if (entry.category === "pending-wipe") page.noteBackfill(group.userId, owner.chats.unqueuedOrgs);
      page.add(entry);
    }
    last = keys[keys.length - 1]!;
  }
  if (groups.length === 0 && list.objects.length > 0) last = list.objects[list.objects.length - 1]!.key;
  return { after: last, done: !list.truncated };
}

// ── legacy: backup/{chatId}/latest.loro ──────────────────────────────────────

async function judgeLegacy(ctx: Ctx, chatId: string): Promise<{ entry: Entry; owner?: OwnerChats }> {
  const key = chatR2Keys.legacyBackup(chatId);
  ctx.budget.spend();
  const object = await ctx.env.BLOBS.head(key);
  if (!object) {
    ctx.budget.spend();
    const other = await ctx.env.BLOBS.list({ prefix: `backup/${chatId}/`, limit: 10 });
    const bytes = other.objects.reduce((n, o) => n + o.size, 0);
    return { entry: unverified({ id: chatId, doBytes: 0, r2Bytes: bytes, r2Keys: other.objects.length }, "unknown-shape") };
  }
  const base: Omit<Entry, "category"> = { id: chatId, chatId, doBytes: 0, r2Bytes: object.size, r2Keys: 1 };
  // The key carries no user. Its owner is the chat2 room's owner — only when
  // that room exists (its backup does): probing a never-used room id would
  // create it.
  const roomId = chatRoomId(ctx.env.CHAT_ROOMS, chatId);
  if ((await headBackup(ctx, chatR2Keys.backup(roomId.toString()))) === null) {
    return { entry: unverified(base, "no-chat2-room") };
  }
  const probe = await safeProbe(ctx, roomId);
  if (typeof probe === "string") return { entry: unverified(base, "probe-error", probe) };
  base.owner = probe.owner;
  base.lastActivityAt = Math.max(probe.lastActivityAt, object.uploaded.getTime());
  if (probe.owner === null) return { entry: unverified(base, "no-owner") };
  const owner = await ctx.owners.resolve(probe.owner);
  if (!owner.ok) return { entry: unverified(base, owner.reason, owner.detail) };
  const idle = probe.sockets === 0 && base.lastActivityAt < ctx.cutoff;
  const entry = fromVerdict(base, classifyChat(owner.chats, chatId, idle));
  if (entry.category === "orphan") entry.keys = [key];
  return { entry, owner: owner.chats };
}

async function scanLegacy(ctx: Ctx, page: PageBuilder, after: string, limit: number) {
  ctx.budget.spend();
  const list = await ctx.env.BLOBS.list({ prefix: "backup/", delimiter: "/", limit, ...(after ? { startAfter: after } : {}) });
  let last = after;
  for (const prefix of list.delimitedPrefixes) {
    if (ctx.budget.low) return { after: last, done: false };
    if (!NON_LEGACY_BACKUP_PREFIXES.has(prefix)) {
      const chatId = parseLegacyPrefix(prefix);
      if (chatId === undefined) page.add(unverified({ id: prefix, doBytes: 0, r2Bytes: 0, r2Keys: 0 }, "malformed-key"));
      else {
        const { entry, owner } = await judgeLegacy(ctx, chatId);
        if (entry.category === "pending-wipe" && owner) page.noteBackfill(entry.owner!, owner.unqueuedOrgs);
        page.add(entry);
      }
    }
    last = afterPrefix(prefix);
  }
  return { after: last, done: !list.truncated };
}

// ── delete: re-verify a dry run's orphans, then remove them ──────────────────

type Recheck = { deleted: true; doBytes: number; r2Bytes: number; r2Keys: number } | { deleted: false; reason: string };

const keptFrom = (entry: Entry): Recheck => ({ deleted: false, reason: entry.category === "unverified" ? (entry.reason ?? "unverified") : entry.category });

async function recheckRoom(ctx: Ctx, listed: Entry): Promise<Recheck> {
  const doId = listed.id;
  const { entry } = await judgeRoom(ctx, doId, await headBackup(ctx, chatR2Keys.backup(doId)));
  if (entry.owner !== undefined && entry.owner !== listed.owner) return { deleted: false, reason: "owner-changed" };
  if (entry.category !== "orphan") return keptFrom(entry);
  ctx.budget.spend();
  // Same owner as verified; the room refuses if anything moved since the cutoff.
  const wiped = await wipeChatRoom(ctx.env.CHAT_ROOMS, ctx.env.CHAT_ROOMS.idFromString(doId), entry.owner!, { quietSince: ctx.cutoff });
  if (!wiped.ok) return { deleted: false, reason: wiped.foreign ? "owner-changed" : "active" in wiped ? "recent-activity" : "wipe-error" };
  ctx.budget.spend();
  // Only the room's own backup: a chat id's other families are their own
  // candidates (tool-blobs, legacy), listed and re-verified separately.
  const sent = await deleteChatR2(ctx.env.BLOBS, { doId });
  return { deleted: true, doBytes: entry.doBytes, r2Bytes: entry.r2Bytes, r2Keys: sent };
}

async function recheckToolBlobs(ctx: Ctx, listed: Entry): Promise<Recheck> {
  const parsed = parseToolBlobKey(`${listed.id}x`);
  if (!parsed || parsed.prefix !== listed.id) return { deleted: false, reason: "malformed-key" };
  const present: R2Object[] = [];
  let cursor: string | undefined;
  do {
    ctx.budget.spend();
    const page = await ctx.env.BLOBS.list({ prefix: listed.id, limit: 1000, ...(cursor ? { cursor } : {}) });
    present.push(...page.objects);
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor !== undefined);
  const listedKeys = new Set(listed.keys ?? []);
  const targets = present.filter((o) => listedKeys.has(o.key));
  if (targets.length === 0) return { deleted: false, reason: "already-gone" };
  const newest = Math.max(...present.map((o) => o.uploaded.getTime()));
  const owner = await ctx.owners.resolve(parsed.userId);
  if (!owner.ok) return { deleted: false, reason: owner.reason };
  const verdict = classifyChat(owner.chats, parsed.chatId, newest < ctx.cutoff);
  if (verdict.category !== "orphan") return { deleted: false, reason: verdict.reason ?? verdict.category };
  ctx.budget.spend();
  await ctx.env.BLOBS.delete(targets.map((o) => o.key));
  return { deleted: true, doBytes: 0, r2Bytes: targets.reduce((n, o) => n + o.size, 0), r2Keys: targets.length };
}

async function recheckLegacy(ctx: Ctx, listed: Entry): Promise<Recheck> {
  if (!ID_RE.test(listed.id)) return { deleted: false, reason: "malformed-key" };
  const { entry } = await judgeLegacy(ctx, listed.id);
  if (entry.category === "unverified" && entry.reason === "unknown-shape") return { deleted: false, reason: "already-gone" };
  if (entry.owner !== undefined && entry.owner !== listed.owner) return { deleted: false, reason: "owner-changed" };
  if (entry.category !== "orphan") return keptFrom(entry);
  ctx.budget.spend();
  await ctx.env.BLOBS.delete(chatR2Keys.legacyBackup(listed.id));
  return { deleted: true, doBytes: 0, r2Bytes: entry.r2Bytes, r2Keys: 1 };
}

const RECHECK: Record<Family, (ctx: Ctx, entry: Entry) => Promise<Recheck>> = {
  chat2: recheckRoom,
  "tool-blobs": recheckToolBlobs,
  legacy: recheckLegacy
};

// ── the operator surface ─────────────────────────────────────────────────────

const randomBytes = (): Uint8Array => crypto.getRandomValues(new Uint8Array(4));

/** `POST /ops/orphan-sweep`. Body: `{ family, mode?, runId?, cursor?, limit?,
 * minIdleDays?, ids? }` for a dry run; `{ mode: "delete", family, runId,
 * page, from? }` for a delete. */
export async function runSweep(body: Record<string, unknown>, env: Env, deps: SweepDeps = defaultDeps(env)): Promise<Response> {
  const family = parseFamily(body.family);
  if (!family) return json({ error: "bad_family", families: ["legacy", "tool-blobs", "chat2"] }, 400);
  const mode = parseMode(body.mode);
  if (body.runId !== undefined && (typeof body.runId !== "string" || !RUN_ID_RE.test(body.runId))) {
    return json({ error: "bad_run_id" }, 400);
  }
  const budget = new Budget(deps.subrequestBudget);
  return mode === "delete"
    ? deletePage(body, family, env, deps, budget)
    : scanPage(body, family, env, deps, budget);
}

async function scanPage(body: Record<string, unknown>, family: Family, env: Env, deps: SweepDeps, budget: Budget): Promise<Response> {
  const now = deps.now();
  const runId = typeof body.runId === "string" ? body.runId : newRunId(now, randomBytes());
  const cursor = decodeCursor(body.cursor);
  const limit = parseLimit(family, body.limit);
  const minIdleDays = parseMinIdleDays(body.minIdleDays);
  const ids = family === "chat2" ? parseIds(body.ids, limit) : undefined;
  const ctx: Ctx = { env, budget, owners: new Owners(env, deps, budget, true), cutoff: idleCutoff(now, minIdleDays) };
  const builder = new PageBuilder();
  const result =
    family === "chat2"
      ? await scanChat2(ctx, builder, cursor.after, limit, ids)
      : family === "tool-blobs"
        ? await scanToolBlobs(ctx, builder, cursor.after, limit)
        : await scanLegacy(ctx, builder, cursor.after, limit);
  const done = result.done;
  const remaining = "remaining" in result ? (result.remaining as string[]) : [];
  const cursorOut = ids ? encodeCursor({ after: "", page: cursor.page + 1 }) : done ? null : encodeCursor({ after: result.after, page: cursor.page + 1 });
  const report: ScanPage = {
    version: 1,
    kind: "scan",
    runId,
    family,
    page: cursor.page,
    at: now,
    minIdleDays,
    source: ids ? "ids" : "r2",
    cursorIn: typeof body.cursor === "string" ? body.cursor : null,
    cursorOut,
    done,
    counts: builder.counts,
    reasons: builder.reasons,
    orphans: builder.orphans,
    pendingWipe: builder.pendingWipe,
    unverified: builder.unverified,
    liveSample: builder.liveSample,
    backfill: builder.backfills(),
    ...(remaining.length > 0 ? { remaining } : {}),
    subrequests: budget.used
  };
  const key = reportKey(runId, family, cursor.page);
  await env.BLOBS.put(key, JSON.stringify(report), { httpMetadata: { contentType: "application/json" } });
  console.log(JSON.stringify({ orphanSweep: "dry-run", runId, family, page: cursor.page, done, counts: countSummary(report.counts), subrequests: budget.used }));
  return json({
    mode: "dry-run",
    runId,
    family,
    page: cursor.page,
    report: key,
    done,
    cursor: cursorOut,
    counts: report.counts,
    reasons: report.reasons,
    ...(report.remaining ? { remaining: report.remaining } : {}),
    subrequests: budget.used
  });
}

const countSummary = (counts: Tallies) =>
  Object.fromEntries(Object.entries(counts).map(([k, t]) => [k, t.count]));

async function deletePage(body: Record<string, unknown>, family: Family, env: Env, deps: SweepDeps, budget: Budget): Promise<Response> {
  if (typeof body.runId !== "string") return json({ error: "run_id_required", message: "delete acts only on a dry run's report" }, 400);
  const page = body.page;
  if (typeof page !== "number" || !Number.isInteger(page) || page < 0) return json({ error: "bad_page" }, 400);
  const from = typeof body.from === "number" && Number.isInteger(body.from) && body.from > 0 ? body.from : 0;
  const key = reportKey(body.runId, family, page);
  const object = await env.BLOBS.get(key);
  if (!object) return json({ error: "no_such_report", report: key }, 404);
  const report = (await object.json()) as ScanPage;
  if (report.kind !== "scan" || report.family !== family || report.runId !== body.runId) {
    return json({ error: "bad_report", report: key }, 409);
  }
  const now = deps.now();
  if (now - report.at > MAX_REPORT_AGE_MS) return json({ error: "report_too_old", report: key, at: report.at }, 409);
  // Re-verification uses fresh reads for every candidate (no owner cache) and
  // the idle window the dry run used, measured from now.
  const ctx: Ctx = { env, budget, owners: new Owners(env, deps, budget, false), cutoff: idleCutoff(now, report.minIdleDays) };
  const deleted = emptyTallies().orphan;
  const kept: Record<string, number> = {};
  const outcomes: { id: string; deleted: boolean; reason?: string }[] = [];
  let next: number | null = null;
  for (let i = from; i < report.orphans.length; i++) {
    if (budget.low) {
      next = i;
      break;
    }
    const entry = report.orphans[i]!;
    let outcome: Recheck;
    try {
      outcome = await RECHECK[family](ctx, entry);
    } catch (err) {
      outcome = { deleted: false, reason: `error: ${String(err).slice(0, 120)}` };
    }
    if (outcome.deleted) addTally(deleted, outcome);
    else kept[outcome.reason] = (kept[outcome.reason] ?? 0) + 1;
    outcomes.push({ id: entry.id, deleted: outcome.deleted, ...(outcome.deleted ? {} : { reason: outcome.reason }) });
  }
  // Tombstones without a wipe entry: hand them to the deferred wipe (its own
  // grace, re-check and ownership gate), once per page.
  let backfillQueued = 0;
  if (from === 0) {
    for (const { userId, orgs } of report.backfill ?? []) {
      for (const org of orgs) {
        if (!ID_RE.test(org)) continue;
        budget.spend();
        try {
          const ns = env.REGISTRY_ROOMS;
          const response = await ns.get(ns.idFromName(`reg1/${org}/${userId}`)).fetch("https://registry/internal/backfill", {
            method: "POST",
            body: JSON.stringify({ userId })
          });
          if (response.ok && ((await response.json()) as { queued?: unknown }).queued === true) backfillQueued += 1;
        } catch {
          /* the room's next authed request backfills anyway */
        }
      }
    }
  }
  const resultKey = reportKey(body.runId, family, page, from === 0 ? ".delete" : `.delete-${from}`);
  await env.BLOBS.put(resultKey, JSON.stringify({
    version: 1, kind: "delete", runId: body.runId, family, page, from, at: now, deleted, kept, outcomes, next, backfillQueued,
    subrequests: budget.used
  }), { httpMetadata: { contentType: "application/json" } });
  console.log(JSON.stringify({ orphanSweep: "delete", runId: body.runId, family, page, from, deleted: deleted.count, kept, next, subrequests: budget.used }));
  return json({ mode: "delete", runId: body.runId, family, page, from, report: resultKey, deleted, kept, next, backfillQueued, subrequests: budget.used });
}

/** Pages read per report call (each one R2 get). */
const REPORT_PAGES_PER_CALL = 200;

/** `GET /ops/orphan-sweep/report?runId=&cursor=`: the run's scan pages summed
 * per family, its delete results, and each family's page numbers.
 * `&family=&page=` instead returns that one page in full. */
export async function readReport(url: URL, env: Env): Promise<Response> {
  const runId = url.searchParams.get("runId") ?? "";
  if (!RUN_ID_RE.test(runId)) return json({ error: "bad_run_id" }, 400);
  const pageFamily = parseFamily(url.searchParams.get("family"));
  const pageRaw = url.searchParams.get("page");
  if (pageFamily && pageRaw !== null && /^\d{1,5}$/.test(pageRaw)) {
    // One scan page verbatim (and its delete result, if any): the orphans it
    // lists, with their keys, owners and sizes.
    const scan = await env.BLOBS.get(reportKey(runId, pageFamily, Number(pageRaw)));
    if (!scan) return json({ error: "no_such_report" }, 404);
    const deleted = await env.BLOBS.get(reportKey(runId, pageFamily, Number(pageRaw), ".delete"));
    return json({ scan: await scan.json(), delete: deleted ? await deleted.json() : null });
  }
  const cursor = url.searchParams.get("cursor") ?? undefined;
  const list = await env.BLOBS.list({ prefix: `${REPORT_PREFIX}${runId}/`, limit: REPORT_PAGES_PER_CALL, ...(cursor ? { cursor } : {}) });
  const scans: { family: Family; counts: Tallies; reasons: Record<string, number> }[] = [];
  const pages: Partial<Record<Family, number[]>> = {};
  const deletes: Partial<Record<Family, { deleted: ReturnType<typeof emptyTallies>["orphan"]; kept: Record<string, number>; unfinished: number[] }>> = {};
  for (const object of list.objects) {
    const parsed = parseReportKey(object.key);
    if (!parsed) continue;
    const body = await (await env.BLOBS.get(object.key))?.json<Record<string, unknown>>();
    if (!body) continue;
    if (parsed.kind === "scan") {
      scans.push({ family: parsed.family, counts: body.counts as Tallies, reasons: body.reasons as Record<string, number> });
      (pages[parsed.family] ??= []).push(parsed.page);
    } else {
      const slot = (deletes[parsed.family] ??= { deleted: emptyTallies().orphan, kept: {}, unfinished: [] });
      const deleted = body.deleted as ReturnType<typeof emptyTallies>["orphan"];
      addTally(slot.deleted, deleted);
      for (const [reason, n] of Object.entries(body.kept as Record<string, number>)) slot.kept[reason] = (slot.kept[reason] ?? 0) + n;
      if (body.next !== null) slot.unfinished.push(parsed.page);
    }
  }
  return json({
    runId,
    families: aggregate(scans),
    pages,
    deletes,
    cursor: list.truncated ? list.cursor : null
  });
}
