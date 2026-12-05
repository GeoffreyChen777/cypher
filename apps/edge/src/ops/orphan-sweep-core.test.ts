import { describe, expect, it } from "vitest";
import {
  afterPrefix,
  aggregate,
  chatStatus,
  classifyChat,
  classifyRoom,
  decodeCursor,
  DEFAULT_LIMIT,
  DEFAULT_MIN_IDLE_DAYS,
  emptyTallies,
  encodeCursor,
  idleCutoff,
  knownDocIds,
  MAX_LIMIT,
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
  reportKey,
  RUN_ID_RE,
  secretMatches,
  type RegistryChats
} from "./orphan-sweep-core";

const view = (chats: Partial<RegistryChats>): RegistryChats =>
  ({ seq: 1, rowCount: 1, live: [], deleted: [], wipes: {}, ...chats });

describe("orphan sweep: request parsing", () => {
  it("deletes only for exactly \"delete\"; everything else is a dry run", () => {
    expect(parseMode("delete")).toBe("delete");
    for (const raw of [undefined, null, "", "Delete", "DELETE", "delete ", "dry-run", true, 1, ["delete"], { mode: "delete" }]) {
      expect(parseMode(raw)).toBe("dry-run");
    }
  });
  it("knows three families", () => {
    expect(parseFamily("chat2")).toBe("chat2");
    expect(parseFamily("tool-blobs")).toBe("tool-blobs");
    expect(parseFamily("legacy")).toBe("legacy");
    expect(parseFamily("registry")).toBeUndefined();
    expect(parseFamily(undefined)).toBeUndefined();
  });
  it("clamps limits and the idle window", () => {
    expect(parseLimit("chat2", undefined)).toBe(DEFAULT_LIMIT.chat2);
    expect(parseLimit("chat2", 0)).toBe(DEFAULT_LIMIT.chat2);
    expect(parseLimit("chat2", 2.5)).toBe(DEFAULT_LIMIT.chat2);
    expect(parseLimit("chat2", 10_000)).toBe(MAX_LIMIT.chat2);
    expect(parseLimit("tool-blobs", 7)).toBe(7);
    expect(parseMinIdleDays(undefined)).toBe(DEFAULT_MIN_IDLE_DAYS);
    expect(parseMinIdleDays("3")).toBe(DEFAULT_MIN_IDLE_DAYS);
    expect(parseMinIdleDays(0)).toBe(1);
    expect(parseMinIdleDays(-5)).toBe(1);
    expect(parseMinIdleDays(10_000)).toBe(365);
    expect(parseMinIdleDays(7)).toBe(7);
  });
  it("accepts only 64-hex DO ids, de-duplicated and capped", () => {
    const a = "a".repeat(64), b = "b".repeat(64);
    expect(parseIds(undefined, 5)).toBeUndefined();
    expect(parseIds([a, a, b, "A".repeat(64), "short", 7, `${a}0`], 5)).toEqual([a, b]);
    expect(parseIds([a, b], 1)).toEqual([a]);
  });
  it("round-trips cursors and starts over on garbage", () => {
    const cursor = { after: "blob/u/c/k", page: 4 };
    expect(decodeCursor(encodeCursor(cursor))).toEqual(cursor);
    expect(decodeCursor(undefined)).toEqual({ after: "", page: 0 });
    expect(decodeCursor("%%%")).toEqual({ after: "", page: 0 });
    expect(decodeCursor(btoa(JSON.stringify({ after: 3, page: -1 })))).toEqual({ after: "", page: 0 });
  });
  it("names runs and report pages", () => {
    const runId = newRunId(Date.UTC(2026, 10, 28, 12), new Uint8Array([0, 1, 0xab, 0xff, 9]));
    expect(runId).toBe("2026-11-28-0001abff");
    expect(RUN_ID_RE.test(runId)).toBe(true);
    expect(reportKey(runId, "chat2", 3)).toBe("ops/orphan-sweep/2026-11-28-0001abff/chat2/00003.json");
    expect(parseReportKey(reportKey(runId, "chat2", 3))).toEqual({ runId, family: "chat2", page: 3, kind: "scan" });
    expect(parseReportKey(reportKey(runId, "legacy", 12, ".delete"))).toMatchObject({ page: 12, kind: "delete" });
    expect(parseReportKey(reportKey(runId, "legacy", 12, ".delete-7"))).toMatchObject({ kind: "delete" });
    expect(parseReportKey(`ops/orphan-sweep/${runId}/other/00001.json`)).toBeUndefined();
    expect(parseReportKey("ops/orphan-sweep/bad/chat2/00001.json")).toBeUndefined();
  });
});

describe("orphan sweep: key families", () => {
  it("parses tool blob keys by owner and chat", () => {
    expect(parseToolBlobKey("blob/user_1/chat-1/tool-1")).toEqual({ userId: "user_1", chatId: "chat-1", prefix: "blob/user_1/chat-1/" });
    expect(parseToolBlobKey("blob/user_1/chat-1/m1#c1.diff")?.chatId).toBe("chat-1");
    expect(parseToolBlobKey("blob/user_1/chat-1/")).toBeUndefined();
    expect(parseToolBlobKey("blob/user_1/chat-1")).toBeUndefined();
    expect(parseToolBlobKey("blob//chat-1/x")).toBeUndefined();
    expect(parseToolBlobKey("blob/u/bad!/x")).toBeUndefined();
    expect(parseToolBlobKey("backup/u/c/x")).toBeUndefined();
  });
  it("parses chat2 backups by DO id", () => {
    const id = "0f".repeat(32);
    expect(parseChat2BackupKey(`backup/chat2/${id}/latest.json`)).toBe(id);
    expect(parseChat2BackupKey(`backup/chat2/${id}/other.json`)).toBeUndefined();
    expect(parseChat2BackupKey("backup/chat2/abc/latest.json")).toBeUndefined();
  });
  it("never takes backup/chat2/ or backup/registry/ for a retired chat backup", () => {
    expect(parseLegacyPrefix("backup/chat-1/")).toBe("chat-1");
    expect(parseLegacyPrefix("backup/chat2/")).toBeUndefined();
    expect(parseLegacyPrefix("backup/registry/")).toBeUndefined();
    expect(parseLegacyPrefix("backup/bad!/")).toBeUndefined();
    expect(parseLegacyPrefix("backup/a/b/")).toBeUndefined();
  });
  it("resumes after every key under a delimited prefix, before the next prefix", () => {
    const after = afterPrefix("backup/abc/");
    const keys = ["backup/abc/latest.loro", "backup/abc/zzz", "backup/abc-/x", "backup/abcd/latest.loro", "backup/abd/latest.loro"];
    const later = keys.filter((key) => key > after);
    expect(later).toEqual(["backup/abcd/latest.loro", "backup/abd/latest.loro"]);
  });
  it("reads registry org ids from the owner's trust subscribers only", () => {
    expect(orgsFromSubscribers(["reg1/org_a/alice", "reg1/org_b/bob", "reg1/org_c/alice", "reg1/bad!/alice", "x"], "alice"))
      .toEqual(["org_a", "org_c"]);
  });
});

describe("orphan sweep: classification", () => {
  const owner = mergeRegistries([
    { org: "o1", chats: view({ live: ["live-1"], deleted: ["tomb-queued", "tomb-unqueued", "tomb-wiped", "tomb-failed"],
      wipes: { "tomb-queued": "pending", "tomb-wiped": "wiped", "tomb-failed": "failed", "gcd-pending": "pending", "gcd-wiped": "wiped" } }) },
    { org: "o2", chats: view({ live: ["live-2", "tomb-wiped-elsewhere"], deleted: [] }) },
    { org: "o3", chats: view({ deleted: ["tomb-wiped-elsewhere"], wipes: { "tomb-wiped-elsewhere": "wiped" } }) },
    // Backfilled already: a tombstone without an entry had its wipe finished
    // and purged long ago; nothing will queue it again.
    { org: "o4", chats: view({ deleted: ["tomb-purged-entry"], backfilled: true }) }
  ]);
  it("merges registries: live anywhere wins, pending anywhere wins", () => {
    expect(chatStatus(owner, "live-1")).toBe("live");
    expect(chatStatus(owner, "live-2")).toBe("live");
    expect(chatStatus(owner, "tomb-wiped-elsewhere")).toBe("live");
    expect(chatStatus(owner, "tomb-queued")).toBe("pending-wipe");
    expect(chatStatus(owner, "tomb-unqueued")).toBe("pending-wipe");
    expect(chatStatus(owner, "gcd-pending")).toBe("pending-wipe");
    expect(chatStatus(owner, "tomb-wiped")).toBe("gone");
    expect(chatStatus(owner, "tomb-failed")).toBe("gone");
    expect(chatStatus(owner, "gcd-wiped")).toBe("gone");
    expect(chatStatus(owner, "never-seen")).toBe("gone");
    expect(chatStatus(owner, "tomb-purged-entry")).toBe("gone");
    expect(owner.unqueuedOrgs).toEqual(["o1"]);
    const pending = mergeRegistries([
      { org: "a", chats: view({ wipes: { c: "wiped" } }) },
      { org: "b", chats: view({ wipes: { c: "pending" } }) }
    ]);
    expect(chatStatus(pending, "c")).toBe("pending-wipe");
  });
  it("orphans only what is gone and idle", () => {
    expect(classifyChat(owner, "live-1", true)).toEqual({ category: "live", chatId: "live-1" });
    expect(classifyChat(owner, "tomb-queued", true)).toEqual({ category: "pending-wipe", chatId: "tomb-queued" });
    expect(classifyChat(owner, "never-seen", true)).toEqual({ category: "orphan", chatId: "never-seen" });
    expect(classifyChat(owner, "never-seen", false)).toEqual({ category: "unverified", reason: "recent-activity", chatId: "never-seen" });
  });
  it("matches rooms by DO id through the owner's known chats", () => {
    const map = new Map([["d-live", "live-1"], ["d-pending", "tomb-queued"], ["d-wiped", "tomb-wiped"]]);
    expect(classifyRoom(owner, "d-live", map, true).category).toBe("live");
    expect(classifyRoom(owner, "d-live", map, false).category).toBe("live");
    expect(classifyRoom(owner, "d-pending", map, true).category).toBe("pending-wipe");
    expect(classifyRoom(owner, "d-wiped", map, true)).toEqual({ category: "orphan", chatId: "tomb-wiped" });
    expect(classifyRoom(owner, "d-unknown", map, true)).toEqual({ category: "orphan" });
    expect(classifyRoom(owner, "d-unknown", map, false)).toEqual({ category: "unverified", reason: "recent-activity" });
  });
  it("keeps the rooms of every other room-owning row, live or tombstoned, in every family", () => {
    // An idle owner whose registries hold a memory store in o1 and a
    // tombstoned one in o2 (as `GET /internal/chats` reports them).
    const withStores = mergeRegistries([
      { org: "o1", chats: view({ live: ["c-live"], rooms: { memoryStores: ["mem-p-s1", "mem-p-s1-archive"] } }) },
      { org: "o2", chats: view({ rooms: { memoryStores: ["mem-u-k", "mem-u-k-archive"] } }) }
    ]);
    expect([...knownDocIds(withStores)].sort()).toEqual(["c-live", "mem-p-s1", "mem-p-s1-archive", "mem-u-k", "mem-u-k-archive"]);
    for (const id of ["mem-p-s1", "mem-p-s1-archive", "mem-u-k", "mem-u-k-archive"]) {
      expect(chatStatus(withStores, id)).toBe("live");
      // legacy and tool-blobs classify by doc id …
      expect(classifyChat(withStores, id, true)).toEqual({ category: "live", chatId: id, roomKind: "memoryStores" });
      // … chat2 by DO id through the same known set.
      expect(classifyRoom(withStores, `do-${id}`, new Map([[`do-${id}`, id]]), true))
        .toEqual({ category: "live", chatId: id, roomKind: "memoryStores" });
    }
    // An unknown room of the same owner is still an orphan once idle.
    expect(classifyRoom(withStores, "do-x", new Map([["do-mem-p-s1", "mem-p-s1"]]), true)).toEqual({ category: "orphan" });
    expect(classifyChat(withStores, "mem-p-other", true)).toEqual({ category: "orphan", chatId: "mem-p-other" });
    // A registry answer from before `rooms` existed reads as none.
    expect(mergeRegistries([{ org: "o", chats: view({}) }]).kept.size).toBe(0);
  });
  it("puts the idle cutoff minIdleDays before now", () => {
    expect(idleCutoff(100 * 86_400_000, 30)).toBe(70 * 86_400_000);
  });
});

describe("orphan sweep: secret and report", () => {
  it("compares secrets exactly", async () => {
    expect(await secretMatches("a".repeat(40), "a".repeat(40))).toBe(true);
    expect(await secretMatches("a".repeat(39), "a".repeat(40))).toBe(false);
    expect(await secretMatches("", "a".repeat(40))).toBe(false);
    expect(await secretMatches("b".repeat(40), "a".repeat(40))).toBe(false);
  });
  it("sums pages per family", () => {
    const page = (orphans: number, bytes: number) => {
      const counts = emptyTallies();
      counts.orphan = { count: orphans, doBytes: bytes, r2Bytes: 1, r2Keys: orphans };
      counts.unverified.count = 1;
      return counts;
    };
    const out = aggregate([
      { family: "chat2", counts: page(2, 100), reasons: { "no-owner": 1 } },
      { family: "chat2", counts: page(3, 50), reasons: { "no-owner": 1, "orgs-error": 2 } },
      { family: "legacy", counts: page(1, 0), reasons: {} }
    ]);
    expect(out.chat2?.pages).toBe(2);
    expect(out.chat2?.counts.orphan).toEqual({ count: 5, doBytes: 150, r2Bytes: 2, r2Keys: 5 });
    expect(out.chat2?.counts.unverified.count).toBe(2);
    expect(out.chat2?.reasons).toEqual({ "no-owner": 2, "orgs-error": 2 });
    expect(out.legacy?.counts.orphan.count).toBe(1);
    expect(out["tool-blobs"]).toBeUndefined();
  });
});
