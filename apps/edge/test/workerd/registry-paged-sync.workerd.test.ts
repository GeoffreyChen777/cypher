/**
 * RegistryRoom paginated HTTPS pull (`GET /rows?paged=1`) and capability-gated
 * WebSocket `state_paged` handoff (`caps: ["paged_sync"]`).
 */
import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { AUTH_USER_HEADER, type Env } from "../../src/env";
import { RegistryRoom } from "../../src/registry/registry-room";
import type { Op, Row } from "../../src/registry/registry-core";
import { peer } from "./support";

const ENV = { NOTIFICATIONS_ENABLED: "false" } as Env;

const req = (path: string, method = "GET", body?: BodyInit) =>
  new Request(`https://registry${path}`, {
    method,
    headers: { [AUTH_USER_HEADER]: "u", "content-type": "application/json" },
    body
  });

const hlc = (n: number, device = "host") =>
  `${String(1_800_000_000_000 + n).padStart(13, "0")}-000001-${device}`;

const pushBatch = async (room: RegistryRoom, batch: string, ops: Op[], device = "host") => {
  const res = await room.fetch(req(`/push?device=${device}`, "POST", JSON.stringify({ batch, ops })));
  expect(res.status).toBe(200);
  return (await res.json()) as { batch: string; seq: number; applied: number };
};

interface PagedResponse {
  seq: number;
  full: boolean;
  gcFloor: number;
  rows: Row[];
  presence: Record<string, number>;
  hasMore?: boolean;
  nextAfterKind?: string;
  nextAfterId?: string;
  nextSince?: number;
}

const getRows = async (room: RegistryRoom, query = ""): Promise<PagedResponse> => {
  const res = await room.fetch(req(`/rows${query}`));
  expect(res.status).toBe(200);
  return (await res.json()) as PagedResponse;
};

const withSockets = (state: DurableObjectState, getSockets: () => WebSocket[]): DurableObjectState =>
  new Proxy(state, {
    get(target, key) {
      if (key === "getWebSockets") return getSockets;
      const value = Reflect.get(target, key, target);
      return typeof value === "function" ? value.bind(target) : value;
    }
  }) as DurableObjectState;

const parseFrames = (frames: string[]) =>
  frames.map((f) => JSON.parse(f) as Record<string, unknown>);

describe("RegistryRoom paged sync", () => {
  it("preserves legacy GET /rows shape and paginates full scans with concurrent-write catch-up", async () => {
    await runInDurableObject(
      env.TEST_LOG.get(env.TEST_LOG.idFromName("paged-full-concurrent")),
      async (_, state) => {
        const room = new RegistryRoom(state, ENV);
        try {
          // Seed 10 rows across two kinds so keyset ordering spans kind & id.
          const ops: Op[] = [];
          for (let i = 0; i < 6; i++) {
            ops.push({
              kind: "chats",
              id: `c-${String(i).padStart(2, "0")}`,
              op: "upsert",
              hlc: hlc(i + 1),
              set: { id: `c-${String(i).padStart(2, "0")}`, title: `Chat ${i}` }
            });
          }
          for (let i = 0; i < 4; i++) {
            ops.push({
              kind: "sessions",
              id: `s-${String(i).padStart(2, "0")}`,
              op: "upsert",
              hlc: hlc(20 + i),
              set: { chatId: `c-${String(i).padStart(2, "0")}`, status: "idle" }
            });
          }
          const seeded = await pushBatch(room, "seed", ops);
          expect(seeded.seq).toBe(1);

          // Unpaged GET /rows stays 100% backward compatible (no pagination fields).
          const legacy = await getRows(room);
          expect(legacy.full).toBe(true);
          expect(legacy.rows).toHaveLength(10);
          expect(legacy).not.toHaveProperty("hasMore");
          expect(legacy).not.toHaveProperty("nextAfterKind");
          expect(legacy).not.toHaveProperty("nextAfterId");
          expect(legacy).not.toHaveProperty("nextSince");

          // Page 1 of full scan (maxRows=3) captures baseSeq = 1.
          const p1 = await getRows(room, "?paged=1&maxRows=3");
          expect(p1.full).toBe(true);
          expect(p1.seq).toBe(1);
          expect(p1.hasMore).toBe(true);
          expect(p1.rows.map((r) => `${r.kind}/${r.id}`)).toEqual([
            "chats/c-00",
            "chats/c-01",
            "chats/c-02"
          ]);
          expect(p1.nextAfterKind).toBe("chats");
          expect(p1.nextAfterId).toBe("c-02");
          const baseSeq = p1.seq;

          // Concurrent writes happen mid-scan: mutate already-scanned c-00,
          // delete c-01, and add a brand-new row z-99.
          const mid = await pushBatch(room, "mid-scan", [
            {
              kind: "chats",
              id: "c-00",
              op: "update",
              hlc: hlc(100),
              set: { title: "Renamed mid-scan" }
            },
            {
              kind: "chats",
              id: "c-01",
              op: "delete",
              hlc: hlc(101)
            },
            {
              kind: "spaces",
              id: "z-99",
              op: "upsert",
              hlc: hlc(102),
              set: { path: "/tmp/new" }
            }
          ]);
          expect(mid.seq).toBe(2);

          // Finish remaining full pages using keyset cursor.
          const collected = new Map<string, Row>();
          for (const r of p1.rows) collected.set(`${r.kind}/${r.id}`, r);
          let ak = p1.nextAfterKind;
          let ai = p1.nextAfterId;
          let pages = 1;
          while (ak !== undefined && ai !== undefined) {
            const page = await getRows(
              room,
              `?paged=1&maxRows=3&afterKind=${encodeURIComponent(ak)}&afterId=${encodeURIComponent(ai)}`
            );
            expect(page.full).toBe(true);
            for (const r of page.rows) collected.set(`${r.kind}/${r.id}`, r);
            pages += 1;
            if (page.hasMore) {
              ak = page.nextAfterKind;
              ai = page.nextAfterId;
            } else {
              expect(page.nextAfterKind).toBeUndefined();
              expect(page.nextAfterId).toBeUndefined();
              break;
            }
          }
          expect(pages).toBeGreaterThanOrEqual(4);
          // c-00 still has stale title from page 1 until baseSeq delta catch-up runs.
          expect(collected.get("chats/c-00")?.fields.title).toBe("Chat 0");
          expect(collected.get("chats/c-01")?.deleted).toBe(false);

          // Delta catch-up from baseSeq reconciles every concurrent write.
          const catchUp = await getRows(room, `?paged=1&since=${baseSeq}`);
          expect(catchUp.full).toBe(false);
          expect(catchUp.hasMore).toBe(false);
          expect(catchUp.seq).toBe(2);
          for (const r of catchUp.rows) collected.set(`${r.kind}/${r.id}`, r);
          expect(collected.get("chats/c-00")?.fields.title).toBe("Renamed mid-scan");
          expect(collected.get("chats/c-01")?.deleted).toBe(true);
          expect(collected.get("spaces/z-99")?.fields.path).toBe("/tmp/new");
          expect(collected.size).toBe(11);
        } finally {
          await state.storage.deleteAlarm();
        }
      }
    );
  });

  it("never deadlocks when a single row exceeds maxBytes", async () => {
    await runInDurableObject(
      env.TEST_LOG.get(env.TEST_LOG.idFromName("paged-oversized-row")),
      async (_, state) => {
        const room = new RegistryRoom(state, ENV);
        try {
          // Build a single row > 64 KiB (MIN_PAGE_BYTES) via multiple field ops
          // (each individual op stays under the 16 KiB MAX_OP_BYTES cap).
          const chunk = "x".repeat(14_000);
          for (let f = 0; f < 6; f++) {
            await pushBatch(room, `big-${f}`, [
              {
                kind: "chats",
                id: "huge-01",
                op: "upsert",
                hlc: hlc(f + 1),
                set: { [`field${f}`]: chunk }
              }
            ]);
          }
          await pushBatch(room, "after-huge", [
            {
              kind: "chats",
              id: "small-02",
              op: "upsert",
              hlc: hlc(100),
              set: { title: "small" }
            }
          ]);

          // Request with minimal byte budget (64 KiB, clamped if smaller).
          const p1 = await getRows(room, "?paged=1&maxBytes=1024");
          expect(p1.full).toBe(true);
          expect(p1.rows).toHaveLength(1);
          expect(p1.rows[0]!.id).toBe("huge-01");
          expect(p1.hasMore).toBe(true);
          expect(p1.nextAfterKind).toBe("chats");
          expect(p1.nextAfterId).toBe("huge-01");

          const p2 = await getRows(
            room,
            `?paged=1&maxBytes=1024&afterKind=${encodeURIComponent(p1.nextAfterKind!)}&afterId=${encodeURIComponent(p1.nextAfterId!)}`
          );
          expect(p2.full).toBe(true);
          expect(p2.hasMore).toBe(false);
          expect(p2.rows.map((r) => r.id)).toEqual(["small-02"]);
        } finally {
          await state.storage.deleteAlarm();
        }
      }
    );
  });

  it("paginates delta pulls along atomic seq batch boundaries", async () => {
    await runInDurableObject(
      env.TEST_LOG.get(env.TEST_LOG.idFromName("paged-delta-seq")),
      async (_, state) => {
        const room = new RegistryRoom(state, ENV);
        try {
          // seq 1: 1 baseline row
          await pushBatch(room, "b1", [
            { kind: "chats", id: "base", op: "upsert", hlc: hlc(1), set: { title: "base" } }
          ]);
          // seq 2: 2 rows
          await pushBatch(room, "b2", [
            { kind: "chats", id: "s2-a", op: "upsert", hlc: hlc(2), set: { title: "a" } },
            { kind: "chats", id: "s2-b", op: "upsert", hlc: hlc(3), set: { title: "b" } }
          ]);
          // seq 3: 4 rows (larger than maxRows=3 — must STILL stay intact on its own page!)
          await pushBatch(room, "b3", [
            { kind: "chats", id: "s3-a", op: "upsert", hlc: hlc(4), set: { title: "a" } },
            { kind: "chats", id: "s3-b", op: "upsert", hlc: hlc(5), set: { title: "b" } },
            { kind: "chats", id: "s3-c", op: "upsert", hlc: hlc(6), set: { title: "c" } },
            { kind: "chats", id: "s3-d", op: "upsert", hlc: hlc(7), set: { title: "d" } }
          ]);
          // seq 4: 2 rows
          await pushBatch(room, "b4", [
            { kind: "chats", id: "s4-a", op: "upsert", hlc: hlc(8), set: { title: "a" } },
            { kind: "chats", id: "s4-b", op: "upsert", hlc: hlc(9), set: { title: "b" } }
          ]);

          // Page 1 from since=1 with maxRows=3: emits seq 2 (2 rows); seq 3 (4 rows)
          // would exceed maxRows=3 so it stops BEFORE seq 3 without splitting it.
          const p1 = await getRows(room, "?paged=1&since=1&maxRows=3");
          expect(p1.full).toBe(false);
          expect(p1.seq).toBe(2);
          expect(p1.hasMore).toBe(true);
          expect(p1.nextSince).toBe(2);
          expect(p1.rows.map((r) => r.id)).toEqual(["s2-a", "s2-b"]);

          // Page 2 from since=2 with maxRows=3: emits ALL 4 rows of seq 3 atomically
          // (never splits a seq batch even when > maxRows) and stops before seq 4.
          const p2 = await getRows(room, "?paged=1&since=2&maxRows=3");
          expect(p2.full).toBe(false);
          expect(p2.seq).toBe(3);
          expect(p2.hasMore).toBe(true);
          expect(p2.nextSince).toBe(3);
          expect(p2.rows.map((r) => r.id)).toEqual(["s3-a", "s3-b", "s3-c", "s3-d"]);

          // Page 3 from since=3: final page emits seq 4 and sets hasMore=false, seq=roomSeq.
          const p3 = await getRows(room, "?paged=1&since=3&maxRows=3");
          expect(p3.full).toBe(false);
          expect(p3.seq).toBe(4);
          expect(p3.hasMore).toBe(false);
          expect(p3.nextSince).toBeUndefined();
          expect(p3.rows.map((r) => r.id)).toEqual(["s4-a", "s4-b"]);
        } finally {
          await state.storage.deleteAlarm();
        }
      }
    );
  });

  it("gates WS state_paged on paged_sync cap, keeps socket unready, and joins on same WS re-hello", async () => {
    await runInDurableObject(
      env.TEST_LOG.get(env.TEST_LOG.idFromName("paged-ws-handoff")),
      async (_, state) => {
        const legacy = peer("legacy-ios");
        const capable = peer("ipad-new");
        const writer = peer("mac-writer");
        let sockets: WebSocket[] = [writer.ws];
        const ctx = withSockets(state, () => sockets);
        const room = new RegistryRoom(ctx, ENV);
        try {
          // Writer joins first while room is small.
          await room.webSocketMessage(
            writer.ws,
            JSON.stringify({
              t: "hello",
              cursor: null,
              device: "mac-writer",
              caps: ["trust", "conn_presence", "paged_sync"]
            })
          );
          expect(parseFrames(writer.frames).some((f) => f.t === "state")).toBe(true);

          // Populate > 512 KiB (~600 KiB: 50 rows x 12 KiB each) in one batch.
          const payload = "a".repeat(12_000);
          const bulkOps: Op[] = [];
          for (let i = 0; i < 50; i++) {
            bulkOps.push({
              kind: "chats",
              id: `bulk-${String(i).padStart(3, "0")}`,
              op: "upsert",
              hlc: hlc(i + 1),
              set: { id: `bulk-${String(i).padStart(3, "0")}`, preview: payload }
            });
          }
          const bulk = await pushBatch(room, "bulk-1", bulkOps);
          expect(bulk.seq).toBe(1);

          // 1. Legacy socket WITHOUT paged_sync still receives a single full `state` frame.
          sockets = [writer.ws, legacy.ws];
          await room.webSocketMessage(
            legacy.ws,
            JSON.stringify({ t: "hello", cursor: null, device: "legacy-ios", caps: ["trust"] })
          );
          const legacyFrames = parseFrames(legacy.frames);
          expect(legacyFrames.some((f) => f.t === "state_paged")).toBe(false);
          const legacyState = legacyFrames.find((f) => f.t === "state")!;
          expect(legacyState.full).toBe(true);
          expect((legacyState.rows as Row[]).length).toBe(50);

          // 2. Capable socket WITH paged_sync gets `state_paged` and stays unready.
          sockets = [writer.ws, legacy.ws, capable.ws];
          await room.webSocketMessage(
            capable.ws,
            JSON.stringify({
              t: "hello",
              cursor: null,
              device: "ipad-new",
              caps: ["trust", "conn_presence", "paged_sync"]
            })
          );
          const firstReply = parseFrames(capable.frames);
          expect(firstReply).toEqual([{ t: "state_paged", seq: 1, full: true, gcFloor: 0 }]);

          // A concurrent write while `capable` is unready MUST NOT broadcast `rows` to it.
          const writerPushed = await pushBatch(room, "live-during-page", [
            {
              kind: "chats",
              id: "live-new",
              op: "upsert",
              hlc: hlc(500),
              set: { id: "live-new", title: "Arrived while paging" }
            }
          ]);
          expect(writerPushed.seq).toBe(2);
          // Legacy (ready) received the broadcast; capable (unready) did NOT.
          expect(parseFrames(legacy.frames).some((f) => f.t === "rows" && f.seq === 2)).toBe(true);
          expect(parseFrames(capable.frames)).toHaveLength(1);

          // Capable pages full rows over HTTPS (recording baseSeq = 1 from page 1).
          const p1 = await getRows(room, "?paged=1&maxBytes=262144");
          expect(p1.full).toBe(true);
          expect(p1.hasMore).toBe(true);
          const baseSeq = p1.seq; // 2 (or 1 if pulled before push); let's test explicit re-hello at cursor=1
          expect(baseSeq).toBe(2);

          // Re-send hello on the SAME WebSocket with cursor=1 (as if paged before seq 2).
          // Delta since cursor=1 is just 1 small row (< 512 KiB), so it joins immediately!
          await room.webSocketMessage(
            capable.ws,
            JSON.stringify({
              t: "hello",
              cursor: 1,
              device: "ipad-new",
              caps: ["trust", "conn_presence", "paged_sync"]
            })
          );
          const afterSecondHello = parseFrames(capable.frames);
          const joinedState = afterSecondHello.find((f) => f.t === "state")!;
          expect(joinedState).toBeDefined();
          expect(joinedState.seq).toBe(2);
          expect(joinedState.full).toBe(false);
          expect((joinedState.rows as Row[]).map((r) => r.id)).toEqual(["live-new"]);
          expect(joinedState.connPresence).toBe(true);

          // Subsequent push now broadcasts to `capable` because it is ready.
          await pushBatch(room, "after-join", [
            { kind: "chats", id: "live-after", op: "upsert", hlc: hlc(501), set: { title: "ok" } }
          ]);
          expect(parseFrames(capable.frames).some((f) => f.t === "rows" && f.seq === 3)).toBe(true);

          // 3. Delta state_paged: another capable client with cursor=0 (when gcFloor=0 -> full=false)
          //    whose pending delta exceeds 512 KiB also receives `state_paged` with full=false.
          const deltaCapable = peer("mac-stale");
          sockets = [writer.ws, legacy.ws, capable.ws, deltaCapable.ws];
          await room.webSocketMessage(
            deltaCapable.ws,
            JSON.stringify({
              t: "hello",
              cursor: 0,
              device: "mac-stale",
              caps: ["paged_sync"]
            })
          );
          expect(parseFrames(deltaCapable.frames)).toEqual([
            { t: "state_paged", seq: 3, full: false, gcFloor: 0 }
          ]);
        } finally {
          await state.storage.deleteAlarm();
        }
      }
    );
  });
});
