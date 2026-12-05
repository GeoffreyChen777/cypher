/**
 * Orphan sweep (docs/operations/orphan-sweep.md) on real workerd: real
 * RegistryRooms, ChatRooms and TrustRooms reached by their production names,
 * and a real R2 bucket. Owners' org lists come from a stub WorkOS source plus
 * the real TrustRoom subscriber source.
 *
 * The sweep's clock runs 40 days ahead, so everything seeded "now" is past
 * the 30-day idle window; "recent" rooms get activity stamped after it.
 */
import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { chatR2Keys, CHAT_PROBE_PATH } from "../../src/chat/chat-wipe";
import { AUTH_USER_HEADER, type Env } from "../../src/env";
import { handleOpsRoute } from "../../src/ops/ops-route";
import { runSweep, trustOrgs, type SweepDeps } from "../../src/ops/orphan-sweep";
import type { Family } from "../../src/ops/orphan-sweep-core";
import { encodeHlc, type Op } from "../../src/registry/registry-core";

const DAY = 24 * 60 * 60 * 1000;
const LATER = Date.now() + 40 * DAY;
const sweepEnv = env as unknown as Env;

let counter = 0;
const hlc = (ms = Date.now()) => encodeHlc(ms, counter++ % 1_000_000, "dev1");
const upsert = (id: string): Op => ({ kind: "chats", id, op: "upsert", set: { id, deviceId: "dev1" } as Op["set"], hlc: hlc() });
const tombstone = (id: string): Op => ({ kind: "chats", id, op: "delete", hlc: hlc() });

const registry = (org: string, user: string) => env.REGISTRY_ROOMS.get(env.REGISTRY_ROOMS.idFromName(`reg1/${org}/${user}`));
const roomId = (chatId: string) => env.CHAT_ROOMS.idFromName(`chat2/${chatId}`);
const doId = (chatId: string) => roomId(chatId).toString();
const chatStub = (chatId: string) => env.CHAT_ROOMS.get(roomId(chatId));

async function push(org: string, user: string, ops: Op[]): Promise<void> {
  const response = await registry(org, user).fetch("https://registry/push?device=dev1", {
    method: "POST",
    headers: { [AUTH_USER_HEADER]: user, "content-type": "application/json" },
    body: JSON.stringify({ batch: crypto.randomUUID(), ops })
  });
  expect(response.status).toBe(200);
}

/** Registry SQL, for states no client flow produces quickly (an unqueued
 * tombstone, a finished wipe). */
async function registrySql(org: string, user: string, query: string, ...args: unknown[]): Promise<void> {
  await runInDurableObject(registry(org, user), async (instance, state) => {
    state.storage.sql.exec(query, ...args);
    // A fresh instance re-reads the backfill marker.
    (instance as unknown as { wipes: { backfilled: boolean } }).wipes.backfilled = false;
  });
}

/** A ChatRoom with two log rows owned by `owner`, and its nightly backup. */
async function seedRoom(chatId: string, owner: string, options: { backup?: boolean; activeAt?: number } = {}): Promise<void> {
  for (let i = 0; i < 2; i++) {
    const pushed = await chatStub(chatId).fetch(`https://chat/rows?device=dev1&batchId=${chatId}-b${i}`,
      { method: "POST", headers: { [AUTH_USER_HEADER]: owner }, body: new Uint8Array([1, 2, 3, i]) });
    expect(pushed.status).toBe(200);
  }
  if (options.activeAt !== undefined) {
    await runInDurableObject(chatStub(chatId), async (_instance, state) => {
      state.storage.sql.exec("UPDATE rows SET received_at = ?", options.activeAt);
    });
  }
  if (options.backup !== false) await env.BLOBS.put(chatR2Keys.backup(doId(chatId)), `{"chat":"${chatId}"}`);
}

async function roomRows(chatId: string): Promise<number> {
  return runInDurableObject(chatStub(chatId), async (_instance, state) => {
    const tables = [...state.storage.sql.exec("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'rows'")];
    return tables.length === 0 ? 0 : ([...state.storage.sql.exec("SELECT COUNT(*) AS n FROM rows")][0]?.n as number);
  });
}

const exists = async (key: string) => (await env.BLOBS.head(key)) !== null;

async function allKeys(): Promise<string[]> {
  const keys: string[] = [];
  let cursor: string | undefined;
  do {
    const page = await env.BLOBS.list({ limit: 1000, ...(cursor ? { cursor } : {}) });
    keys.push(...page.objects.map((o) => o.key));
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor);
  return keys.filter((key) => !key.startsWith("ops/")).sort();
}

const ORGS: Record<string, string[] | "error"> = {
  alice: ["o1", "o2"],
  bob: ["o1"],
  carol: "error",
  dave: [],
  erin: [],
  frank: ["o1"],
  gina: ["o1"]
};
const deps = (extra: Partial<SweepDeps> = {}): SweepDeps => ({
  orgSources: [
    async (user) => {
      const orgs = ORGS[user];
      if (orgs === "error") throw new Error("workos unavailable");
      return orgs ?? [];
    },
    trustOrgs(sweepEnv)
  ],
  now: () => LATER,
  ...extra
});

interface ScanAnswer {
  runId: string;
  page: number;
  done: boolean;
  cursor: string | null;
  counts: Record<string, { count: number; doBytes: number; r2Bytes: number; r2Keys: number }>;
  reasons: Record<string, number>;
  report: string;
}

/** Dry-run one family to the end; every page's answer. */
async function dryRun(family: Family, runId?: string, extra: Record<string, unknown> = {}, d = deps()): Promise<ScanAnswer[]> {
  const answers: ScanAnswer[] = [];
  let cursor: string | null = null;
  let id = runId;
  for (let guard = 0; guard < 100; guard++) {
    const response = await runSweep({ family, ...(id ? { runId: id } : {}), ...(cursor ? { cursor } : {}), ...extra }, sweepEnv, d);
    expect(response.status).toBe(200);
    const answer = (await response.json()) as ScanAnswer;
    answers.push(answer);
    id = answer.runId;
    cursor = answer.cursor;
    if (answer.done) return answers;
  }
  throw new Error("dry run did not finish");
}

const total = (answers: ScanAnswer[], category: string) => answers.reduce((n, a) => n + (a.counts[category]?.count ?? 0), 0);

async function deleteRun(family: Family, runId: string, pages: number[], d = deps()) {
  const out: { deleted: { count: number }; kept: Record<string, number>; backfillQueued: number }[] = [];
  for (const page of pages) {
    let from = 0;
    for (let guard = 0; guard < 50; guard++) {
      const response = await runSweep({ mode: "delete", family, runId, page, from }, sweepEnv, d);
      expect(response.status).toBe(200);
      const answer = (await response.json()) as { deleted: { count: number }; kept: Record<string, number>; next: number | null; backfillQueued: number };
      out.push(answer);
      if (answer.next === null) break;
      from = answer.next;
    }
  }
  return out;
}

async function readPage(key: string) {
  return (await (await env.BLOBS.get(key))!.json()) as {
    orphans: { id: string; owner?: string; keys?: string[] }[];
    unverified: { id: string; reason: string }[];
    pendingWipe: { id: string }[];
    backfill: { userId: string; orgs: string[] }[];
  };
}

/** The full scenario: two orgs for alice, other users, every category. */
async function seedScenario(): Promise<void> {
  // alice — o1: live, queued tombstone, finished wipe re-grown by a straggler;
  // o2: live, unqueued tombstone. `a-gone` exists in no registry at all.
  await push("o1", "alice", [upsert("a-live1"), upsert("a-pending"), upsert("a-regrown")]);
  await push("o1", "alice", [tombstone("a-pending"), tombstone("a-regrown")]);
  await registrySql("o1", "alice", "UPDATE chat_wipes SET state = 'wiped', done_at = 1 WHERE chat_id = 'a-regrown'");
  await push("o2", "alice", [upsert("a-live2"), upsert("a-unqueued")]);
  await push("o2", "alice", [tombstone("a-unqueued")]);
  // As in a room not visited since the deploy: no entry, backfill not run.
  await registrySql("o2", "alice", "DELETE FROM chat_wipes WHERE chat_id = 'a-unqueued'");
  await registrySql("o2", "alice", "DELETE FROM meta WHERE key = 'chatWipeBackfill'");
  for (const chat of ["a-live1", "a-live2", "a-pending", "a-unqueued", "a-gone", "a-regrown"]) await seedRoom(chat, "alice");
  await seedRoom("a-recent", "alice", { activeAt: LATER - DAY });

  await push("o1", "bob", [upsert("b-live")]);
  await seedRoom("b-live", "bob");
  await seedRoom("b-gone", "bob");
  await seedRoom("c-room", "carol");
  await seedRoom("d-room", "dave");

  // erin's only registry is known from her TrustRoom's subscribers.
  const subscribed = await env.TRUST_ROOMS.get(env.TRUST_ROOMS.idFromName("t1/erin")).fetch("https://trust/head?subscribe=reg1/o9/erin");
  expect(subscribed.status).toBe(200);
  await push("o9", "erin", [upsert("e-live")]);
  await seedRoom("e-live", "erin");
  await seedRoom("e-gone", "erin");

  // frank's registry is empty but has a backup: reset, not yet re-seeded.
  await env.BLOBS.put(`backup/registry/${env.REGISTRY_ROOMS.idFromName("reg1/o1/frank").toString()}/latest.json`, "{}");
  await seedRoom("f-room", "frank");

  // A backup whose room holds nothing (no owner), and a stray key.
  await env.BLOBS.put(chatR2Keys.backup(doId("nobody")), "{}");
  await env.BLOBS.put("backup/chat2/not-a-do-id/latest.json", "{}");

  for (const key of [
    "blob/alice/a-gone/tool-1", "blob/alice/a-gone/tool-1.diff", "blob/alice/a-live1/tool-1",
    "blob/alice/a-pending/tool-1", "blob/bob/b-gone/tool-1", "blob/carol/c-x/tool-1", "blob/stray"
  ]) await env.BLOBS.put(key, "tool output");

  await env.BLOBS.put(chatR2Keys.legacyBackup("a-gone"), "loro");
  await env.BLOBS.put(chatR2Keys.legacyBackup("a-live1"), "loro");
  await env.BLOBS.put(chatR2Keys.legacyBackup("no-room"), "loro");
  await env.BLOBS.put("backup/weird/other.bin", "?");
}

describe("orphan sweep", () => {
  it("dry run classifies every family, deletes nothing; delete removes only re-verified orphans", async () => {
    await seedScenario();
    const before = await allKeys();
    const rowsBefore = await roomRows("a-gone");
    expect(rowsBefore).toBe(2);

    // ── dry run ──
    const legacy = await dryRun("legacy");
    const runId = legacy[0]!.runId;
    const tools = await dryRun("tool-blobs", runId);
    const rooms = await dryRun("chat2", runId);
    expect(await allKeys()).toEqual(before);
    expect(await roomRows("a-gone")).toBe(2);
    expect(await roomRows("b-gone")).toBe(2);

    expect({ orphan: total(legacy, "orphan"), live: total(legacy, "live"), pending: total(legacy, "pending-wipe"), unverified: total(legacy, "unverified") })
      .toEqual({ orphan: 1, live: 1, pending: 0, unverified: 2 });
    expect(legacy[0]!.reasons).toEqual({ "no-chat2-room": 1, "unknown-shape": 1 });
    expect({ orphan: total(tools, "orphan"), live: total(tools, "live"), pending: total(tools, "pending-wipe"), unverified: total(tools, "unverified") })
      .toEqual({ orphan: 2, live: 1, pending: 1, unverified: 2 });
    expect(tools.reduce((n, a) => n + a.counts.orphan!.r2Keys, 0)).toBe(3);
    expect({ orphan: total(rooms, "orphan"), live: total(rooms, "live"), pending: total(rooms, "pending-wipe"), unverified: total(rooms, "unverified") })
      .toEqual({ orphan: 4, live: 4, pending: 2, unverified: 6 });
    const reasons: Record<string, number> = {};
    for (const answer of rooms) for (const [k, n] of Object.entries(answer.reasons)) reasons[k] = (reasons[k] ?? 0) + n;
    expect(reasons).toEqual({ "recent-activity": 1, "orgs-error": 1, "no-orgs": 1, "registry-reset": 1, "no-owner": 1, "malformed-key": 1 });
    expect(rooms.reduce((n, a) => n + a.counts.orphan!.doBytes, 0)).toBeGreaterThan(0);

    const roomPage = await readPage(rooms[0]!.report);
    expect(roomPage.orphans.map((o) => o.id).sort()).toEqual(["a-gone", "a-regrown", "b-gone", "e-gone"].map(doId).sort());
    expect(roomPage.orphans.find((o) => o.id === doId("b-gone"))).toMatchObject({ owner: "bob", keys: [chatR2Keys.backup(doId("b-gone"))] });
    expect(roomPage.pendingWipe.map((o) => o.id).sort()).toEqual(["a-pending", "a-unqueued"].map(doId).sort());
    expect(roomPage.backfill).toEqual([{ userId: "alice", orgs: ["o2"] }]);

    // The run's report sums the same numbers.
    const report = await handleOpsRoute({
      request: new Request(`https://edge.test/ops/orphan-sweep/report?runId=${runId}`, { headers: { authorization: `Bearer ${"k".repeat(40)}` } }),
      env: { ...sweepEnv, ORPHAN_SWEEP_SECRET: "k".repeat(40) },
      url: new URL(`https://edge.test/ops/orphan-sweep/report?runId=${runId}`),
      parts: []
    });
    const summary = (await report!.json()) as { families: Record<string, { counts: Record<string, { count: number }> }> };
    expect(summary.families.chat2?.counts.orphan?.count).toBe(4);
    expect(summary.families["tool-blobs"]?.counts.orphan?.count).toBe(2);
    expect(summary.families.legacy?.counts.orphan?.count).toBe(1);
    const one = await handleOpsRoute({
      request: new Request("https://edge.test/x", { headers: { authorization: `Bearer ${"k".repeat(40)}` } }),
      env: { ...sweepEnv, ORPHAN_SWEEP_SECRET: "k".repeat(40) },
      url: new URL(`https://edge.test/ops/orphan-sweep/report?runId=${runId}&family=tool-blobs&page=0`),
      parts: []
    });
    const pageBody = (await one!.json()) as { scan: { orphans: { id: string; keys: string[] }[] }; delete: unknown };
    expect(pageBody.scan.orphans.map((o) => o.id).sort()).toEqual(["blob/alice/a-gone/", "blob/bob/b-gone/"]);
    expect(pageBody.scan.orphans.find((o) => o.id === "blob/alice/a-gone/")?.keys).toEqual(["blob/alice/a-gone/tool-1", "blob/alice/a-gone/tool-1.diff"]);
    expect(pageBody.delete).toBeNull();

    // ── delete, in the runbook's order ──
    const pages = (answers: ScanAnswer[]) => answers.map((a) => a.page);
    const dl = await deleteRun("legacy", runId, pages(legacy));
    const dt = await deleteRun("tool-blobs", runId, pages(tools));
    const dr = await deleteRun("chat2", runId, pages(rooms));
    expect(dl.reduce((n, a) => n + a.deleted.count, 0)).toBe(1);
    expect(dt.reduce((n, a) => n + a.deleted.count, 0)).toBe(2);
    expect(dr.reduce((n, a) => n + a.deleted.count, 0)).toBe(4);
    // alice's o2 registry is queued once, by whichever pass reaches it first.
    expect([...dl, ...dt, ...dr].reduce((n, a) => n + a.backfillQueued, 0)).toBe(1);

    // Orphans gone: rooms emptied (alarms too), their R2 objects deleted.
    for (const chat of ["a-gone", "a-regrown", "b-gone", "e-gone"]) {
      expect(await roomRows(chat)).toBe(0);
      expect(await exists(chatR2Keys.backup(doId(chat)))).toBe(false);
    }
    expect(await runInDurableObject(chatStub("b-gone"), (_i, state) => state.storage.getAlarm())).toBeNull();
    expect(await exists(chatR2Keys.legacyBackup("a-gone"))).toBe(false);
    expect(await exists("blob/alice/a-gone/tool-1")).toBe(false);
    expect(await exists("blob/alice/a-gone/tool-1.diff")).toBe(false);
    expect(await exists("blob/bob/b-gone/tool-1")).toBe(false);

    // Everything else untouched: live, pending-wipe, unverified, other users.
    for (const chat of ["a-live1", "a-live2", "a-pending", "a-unqueued", "a-recent", "b-live", "c-room", "d-room", "e-live", "f-room"]) {
      expect(await roomRows(chat)).toBe(2);
      expect(await exists(chatR2Keys.backup(doId(chat)))).toBe(true);
    }
    for (const key of [
      "blob/alice/a-live1/tool-1", "blob/alice/a-pending/tool-1", "blob/carol/c-x/tool-1", "blob/stray",
      chatR2Keys.legacyBackup("a-live1"), chatR2Keys.legacyBackup("no-room"), "backup/weird/other.bin",
      chatR2Keys.backup(doId("nobody")), "backup/chat2/not-a-do-id/latest.json"
    ]) expect(await exists(key)).toBe(true);

    // The unqueued tombstone was handed to the deferred wipe.
    const queued = await runInDurableObject(registry("o2", "alice"), async (_i, state) =>
      [...state.storage.sql.exec("SELECT state FROM chat_wipes WHERE chat_id = 'a-unqueued'")][0]?.state);
    expect(queued).toBe("pending");

    // ── verify: a fresh dry run finds no orphans ──
    const again = [...await dryRun("legacy"), ...await dryRun("tool-blobs"), ...await dryRun("chat2")];
    expect(total(again, "orphan")).toBe(0);
    expect(total(again, "live")).toBe(1 + 1 + 4);
  });

  it("delete re-verifies: a chat that went live, or a room written to, after the dry run is kept", async () => {
    await push("o1", "bob", [upsert("r-keep")]);
    for (const chat of ["r-revived", "r-active", "r-gone"]) await seedRoom(chat, "bob");
    const rooms = await dryRun("chat2");
    const page = await readPage(rooms[0]!.report);
    const listed = page.orphans.map((o) => o.id);
    expect(listed).toEqual(expect.arrayContaining(["r-revived", "r-active", "r-gone"].map(doId)));

    // Between dry run and delete: r-revived gets a live row (in bob's
    // registry), r-active gets a write the idle window sees.
    await push("o1", "bob", [upsert("r-revived")]);
    await runInDurableObject(chatStub("r-active"), async (_i, state) => {
      state.storage.sql.exec("UPDATE rows SET received_at = ?", LATER - DAY);
    });
    const [answer] = await deleteRun("chat2", rooms[0]!.runId, [rooms[0]!.page]);
    expect(answer!.kept).toMatchObject({ live: 1, "recent-activity": 1 });
    expect(await roomRows("r-revived")).toBe(2);
    expect(await roomRows("r-active")).toBe(2);
    expect(await roomRows("r-gone")).toBe(0);
    expect(await exists(chatR2Keys.backup(doId("r-revived")))).toBe(true);
  });

  it("an unverifiable candidate is never deleted, even listed in a forged report", async () => {
    await seedRoom("u-carol", "carol");
    const runId = "2026-11-28-0000beef";
    await env.BLOBS.put(`ops/orphan-sweep/${runId}/chat2/00000.json`, JSON.stringify({
      version: 1, kind: "scan", runId, family: "chat2", page: 0, at: LATER, minIdleDays: 30, backfill: [],
      orphans: [{ category: "orphan", id: doId("u-carol"), owner: "carol", doBytes: 1, r2Bytes: 1, r2Keys: 1 }]
    }));
    const [answer] = await deleteRun("chat2", runId, [0]);
    expect(answer!.deleted.count).toBe(0);
    expect(answer!.kept).toEqual({ "orgs-error": 1 });
    expect(await roomRows("u-carol")).toBe(2);

    // A report older than seven days is refused outright.
    const stale = await runSweep({ mode: "delete", family: "chat2", runId, page: 0 }, sweepEnv, deps({ now: () => LATER + 8 * DAY }));
    expect(stale.status).toBe(409);
    const missing = await runSweep({ mode: "delete", family: "chat2", runId, page: 1 }, sweepEnv, deps());
    expect(missing.status).toBe(404);
  });

  it("pages through with a cursor and resumes when the subrequest budget runs out", async () => {
    for (let i = 0; i < 6; i++) await seedRoom(`p-gone-${i}`, "bob");
    for (let i = 0; i < 5; i++) await env.BLOBS.put(`blob/bob/p-tool-${i}/tool-1`, "x");
    const expectedRooms = Array.from({ length: 6 }, (_, i) => doId(`p-gone-${i}`)).sort();

    // A tiny budget: each call classifies a few rooms, then hands back a cursor.
    const small = await dryRun("chat2", undefined, {}, deps({ subrequestBudget: 40 }));
    expect(small.length).toBeGreaterThan(1);
    expect(small.map((a) => a.page)).toEqual(small.map((_, i) => i));
    const ids: string[] = [];
    for (const answer of small) ids.push(...(await readPage(answer.report)).orphans.map((o) => o.id));
    expect(ids.filter((id) => expectedRooms.includes(id)).sort()).toEqual(expectedRooms);
    expect(new Set(ids).size).toBe(ids.length);

    // A small page limit over R2 objects.
    // (R2 is shared by this file's tests: count this test's keys only.)
    const tools = await dryRun("tool-blobs", undefined, { limit: 2 });
    expect(tools.length).toBeGreaterThan(2);
    const toolIds: string[] = [];
    for (const answer of tools) toolIds.push(...(await readPage(answer.report)).orphans.map((o) => o.id));
    expect(toolIds.filter((id) => id.startsWith("blob/bob/p-tool-")).sort())
      .toEqual(Array.from({ length: 5 }, (_, i) => `blob/bob/p-tool-${i}/`));

    // Operator-supplied ids (the Cloudflare API listing) take the same path.
    const byIds = await runSweep({ family: "chat2", ids: [doId("p-gone-0"), doId("p-gone-1")] }, sweepEnv, deps());
    const answer = (await byIds.json()) as ScanAnswer & { remaining?: string[] };
    expect(answer.counts.orphan!.count).toBe(2);
    expect(answer.done).toBe(true);
    expect(answer.remaining).toBeUndefined();
  });

  it("never orphans a memory store's room or its archive's, live or tombstoned, in chat2 and legacy", async () => {
    // gina is idle: one chat, a live project store, a tombstoned user store,
    // and one room no row of hers owns.
    const store = (id: string, scope: Record<string, string>): Op =>
      ({ kind: "memoryStores", id, op: "upsert", set: { id, scope } as Op["set"], hlc: hlc() });
    await push("o1", "gina", [upsert("g-live"), store("mem-p-g1", { kind: "project", spaceId: "g1" }), store("mem-u-g2", { kind: "you" })]);
    await push("o1", "gina", [{ kind: "memoryStores", id: "mem-u-g2", op: "delete", hlc: hlc() }]);
    const memory = ["mem-p-g1", "mem-p-g1-archive", "mem-u-g2", "mem-u-g2-archive"];
    for (const id of ["g-live", ...memory, "g-unknown"]) {
      await seedRoom(id, "gina");
      await env.BLOBS.put(chatR2Keys.legacyBackup(id), "loro");
    }

    // The registry reports the stores' doc ids apart from its chats.
    const read = await registry("o1", "gina").fetch("https://registry/internal/chats");
    const chats = (await read.json()) as { live: string[]; deleted: string[]; rooms: Record<string, string[]> };
    expect(chats.live).toEqual(["g-live"]);
    expect(chats.deleted).toEqual([]);
    expect(chats.rooms).toEqual({ memoryStores: memory });

    // chat2, by DO id: the four memory rooms are live, the unknown one an orphan.
    const ids = [...memory, "g-unknown"].map(doId);
    const scan = await runSweep({ family: "chat2", ids }, sweepEnv, deps());
    const answer = (await scan.json()) as ScanAnswer;
    expect(answer.counts.live!.count).toBe(4);
    expect(answer.counts.orphan!.count).toBe(1);
    const page = await readPage(answer.report);
    expect(page.orphans.map((o) => o.id)).toEqual([doId("g-unknown")]);

    // legacy, by doc id: the same.
    const legacy = await dryRun("legacy");
    const listed: Record<string, string[]> = { orphans: [], pendingWipe: [], unverified: [] };
    for (const a of legacy) {
      const p = await readPage(a.report);
      listed.orphans!.push(...p.orphans.map((o) => o.id));
      listed.pendingWipe!.push(...p.pendingWipe.map((o) => o.id));
      listed.unverified!.push(...p.unverified.map((o) => o.id));
    }
    expect(listed.orphans).toContain("g-unknown");
    for (const id of ["g-live", ...memory]) {
      for (const ids of Object.values(listed)) expect(ids).not.toContain(id);
    }

    // Deleting both runs' pages (the runbook's order) removes the unknown
    // room only.
    await deleteRun("legacy", legacy[0]!.runId, legacy.map((a) => a.page));
    await deleteRun("chat2", answer.runId, [answer.page]);
    expect(await roomRows("g-unknown")).toBe(0);
    expect(await exists(chatR2Keys.legacyBackup("g-unknown"))).toBe(false);
    for (const id of ["g-live", ...memory]) {
      expect(await roomRows(id)).toBe(2);
      expect(await exists(chatR2Keys.backup(doId(id)))).toBe(true);
      expect(await exists(chatR2Keys.legacyBackup(id))).toBe(true);
    }
  });

  it("refuses the endpoint without the secret and its internal reads from clients", async () => {
    const SECRET = "z".repeat(48);
    const call = (secret: string | undefined, auth?: string) => handleOpsRoute({
      request: new Request("https://edge.test/ops/orphan-sweep", {
        method: "POST", body: JSON.stringify({ family: "chat2" }), headers: auth ? { authorization: auth } : {}
      }),
      env: { ...sweepEnv, ...(secret ? { ORPHAN_SWEEP_SECRET: secret } : {}) },
      url: new URL("https://edge.test/ops/orphan-sweep"),
      parts: ["ops", "orphan-sweep"]
    }, deps());
    expect((await call(undefined, `Bearer ${SECRET}`))!.status).toBe(404);
    expect((await call(SECRET))!.status).toBe(401);
    expect((await call(SECRET, "Bearer nope"))!.status).toBe(401);
    expect((await call(SECRET, `Bearer ${SECRET}`))!.status).toBe(200);

    const user = { [AUTH_USER_HEADER]: "alice" };
    expect((await registry("o1", "alice").fetch("https://registry/internal/chats", { headers: user })).status).toBe(404);
    expect((await registry("o1", "alice").fetch("https://registry/internal/backfill", { method: "POST", headers: user, body: "{\"userId\":\"alice\"}" })).status).toBe(404);
    expect((await chatStub("x").fetch(`https://chat${CHAT_PROBE_PATH}`, { headers: user })).status).toBe(404);
    expect((await env.TRUST_ROOMS.get(env.TRUST_ROOMS.idFromName("t1/alice")).fetch("https://trust/internal/subscribers", { headers: user })).status).toBe(404);
  });
});
