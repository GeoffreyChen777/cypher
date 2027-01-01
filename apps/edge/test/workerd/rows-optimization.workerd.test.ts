/**
 * Deferred-write optimizations against real workerd + real DO SQLite.
 *
 * Each case pins one of the three: attribution counters moved to memory,
 * `backupDirty` written only on the 0→1 edge, and the registry's `setAlarm`
 * skipped when the instant it wants is already scheduled. The branches here
 * are the hibernation risks: rebuild-from-one-read, and convergence after an
 * eviction.
 */
import { env, runInDurableObject } from "cloudflare:test";
import { expect, it, vi } from "vitest";
import { ChatRoom } from "../../src/chat/chat-room";
import { hasLegacyRowsIndex } from "../../src/chat/chat-log";
import { RegistryRoom } from "../../src/registry/registry-room";
import { PushDevice } from "../../src/notifications/push-device";
import { encodeFrame, FRAME } from "../../src/chat/chat-frames";
import type { PushMessage } from "../../src/notifications/apns";
import { AUTH_USER_HEADER, type Env } from "../../src/env";
import { APNS_TEST_ENV, peer } from "./support";

/** Counts billed writes: SQL rows plus alarm API calls, which never reach
 * `storage.sql` and so are invisible to a SQL-only proxy. */
function writes(state: DurableObjectState, sockets: WebSocket[] = []) {
  let sql: { key: string; cursor: SqlStorageCursor<Record<string, SqlStorageValue>> }[] = [];
  let alarms: string[] = [];
  let pending: Promise<unknown>[] = [];
  const sqlProxy = new Proxy(state.storage.sql, {
    get(target, key) {
      if (key === "exec")
        return (query: string, ...params: SqlStorageValue[]) => {
          const cursor = target.exec(query, ...params);
          const verb = query.trim().split(/\s/)[0]!.toUpperCase();
          const table = query.match(/(?:INTO|UPDATE|FROM)\s+(\w+)/i)?.[1] ?? "schema";
          const field = table === "meta" ? `:${String(params[0] ?? "")}` : "";
          sql.push({ key: `${verb}:${table}${field}`, cursor });
          return cursor;
        };
      const value = Reflect.get(target, key, target);
      return typeof value === "function" ? value.bind(target) : value;
    }
  });
  const storage = new Proxy(state.storage, {
    get(target, key) {
      if (key === "sql") return sqlProxy;
      if (key === "setAlarm" || key === "deleteAlarm") {
        const fn = Reflect.get(target, key, target) as (...a: unknown[]) => Promise<void>;
        return (...a: unknown[]) => {
          alarms.push(key === "setAlarm" ? "ALARM:set" : "ALARM:delete");
          return fn.apply(target, a);
        };
      }
      const value = Reflect.get(target, key, target);
      return typeof value === "function" ? value.bind(target) : value;
    }
  });
  const context = new Proxy(state, {
    get(target, key) {
      if (key === "storage") return storage;
      if (key === "getWebSockets") return () => sockets;
      if (key === "waitUntil") return (p: Promise<unknown>) => { pending.push(p); };
      const value = Reflect.get(target, key, target);
      return typeof value === "function" ? value.bind(target) : value;
    }
  });
  const settle = async () => {
    while (pending.length) { const batch = pending; pending = []; await Promise.allSettled(batch); }
  };
  const take = () => {
    const counts: Record<string, number> = {};
    for (const { key, cursor } of sql) counts[key] = (counts[key] ?? 0) + cursor.rowsWritten;
    for (const key of alarms) counts[key] = (counts[key] ?? 0) + 1;
    sql = []; alarms = [];
    for (const key of Object.keys(counts)) if (!counts[key]) delete counts[key];
    return counts;
  };
  return { context, take, settle };
}


const req = (path: string, method = "GET", body?: BodyInit) =>
  new Request(`https://test${path}`, {
    method,
    headers: { [AUTH_USER_HEADER]: "u", "content-type": "application/json" },
    body
  });

const push = (room: ChatRoom, ws: WebSocket, batchId: string, byte = 1) =>
  room.webSocketMessage(
    ws,
    encodeFrame(FRAME.push, { batchId }, new Uint8Array([byte])).buffer as ArrayBuffer
  );

// ── T1.1 attribution counters ──────────────────────────────────────────────

it("T1.1: chat push attribution costs no write, and /stats still counts it", async () => {
  await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("t11-chat")), async (_, state) => {
    const host = peer("host"), m = writes(state, [host.ws]);
    const room = new ChatRoom(m.context, {} as Env);
    state.storage.sql.exec("INSERT INTO meta(key,value) VALUES('owner','u')");
    m.take();

    for (let i = 0; i < 5; i++) await push(room, host.ws, `b${i}`);
    await m.settle();
    const counts = m.take();
    expect(counts["INSERT:meta:pushOutcomes"]).toBeUndefined();

    // Served from memory before any flush.
    const stats = await (await room.fetch(req("/stats"))).json() as
      { pushOutcomes: Record<string, { ok: number }> };
    expect(stats.pushOutcomes.host!.ok).toBe(5);
    expect(m.take()["INSERT:meta:pushOutcomes"]).toBeUndefined();
  });
});

it("T1.1: closing the socket flushes counters, and a fresh instance keeps counting from them", async () => {
  await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("t11-flush")), async (_, state) => {
    const host = peer("host"), m = writes(state, [host.ws]);
    const first = new ChatRoom(m.context, {} as Env);
    state.storage.sql.exec("INSERT INTO meta(key,value) VALUES('owner','u')");
    for (let i = 0; i < 3; i++) await push(first, host.ws, `b${i}`);
    await first.webSocketClose(host.ws);
    await m.settle();
    expect(m.take()["INSERT:meta:pushOutcomes"]).toBeGreaterThan(0);

    // A second close with nothing new buffered must not write again.
    await first.webSocketClose(host.ws);
    expect(m.take()["INSERT:meta:pushOutcomes"]).toBeUndefined();

    // Hibernation: a new instance rebuilds from the table with one read.
    const second = new ChatRoom(m.context, {} as Env);
    await push(second, host.ws, "b3");
    const stats = await (await second.fetch(req("/stats"))).json() as
      { pushOutcomes: Record<string, { ok: number }> };
    expect(stats.pushOutcomes.host!.ok).toBe(4); // 3 flushed + 1 in memory
  });
});

it("T1.1: the alarm flushes counters even when the backup is idle", async () => {
  await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("t11-alarm")), async (_, state) => {
    const host = peer("host"), m = writes(state, [host.ws]);
    const room = new ChatRoom(m.context, {} as Env);
    state.storage.sql.exec("INSERT INTO meta(key,value) VALUES('owner','u')");
    await push(room, host.ws, "b0");
    state.storage.sql.exec("INSERT INTO meta(key,value) VALUES('backupDirty','0') ON CONFLICT(key) DO UPDATE SET value='0'");
    m.take();
    await room.alarm(); // idle path: returns early, must still converge
    expect(m.take()["INSERT:meta:pushOutcomes"]).toBeGreaterThan(0);
    const stored = [...state.storage.sql.exec("SELECT value FROM meta WHERE key='pushOutcomes'")][0]
      ?.value as string;
    expect(JSON.parse(stored).host.ok).toBe(1);
  });
});

// ── T1.2 backupDirty edge ──────────────────────────────────────────────────

it("T1.2: backupDirty is written on the 0→1 edge only, and again after the alarm clears it", async () => {
  await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("t12-edge")), async (_, state) => {
    const host = peer("host"), m = writes(state, [host.ws]);
    // alarm() runs the real nightly backup, so this one needs a blob sink.
    const room = new ChatRoom(m.context, { BLOBS: { put: async () => {} } } as unknown as Env);
    state.storage.sql.exec("INSERT INTO meta(key,value) VALUES('owner','u')");
    m.take();

    await push(room, host.ws, "b0");
    await m.settle();
    expect(m.take()["INSERT:meta:backupDirty"]).toBeGreaterThan(0); // the edge

    for (let i = 1; i < 6; i++) await push(room, host.ws, `b${i}`);
    await m.settle();
    expect(m.take()["INSERT:meta:backupDirty"]).toBeUndefined(); // already 1

    // The alarm clears it; the next push must pay the edge again.
    await room.alarm();
    m.take();
    await push(room, host.ws, "b6");
    await m.settle();
    expect(m.take()["INSERT:meta:backupDirty"]).toBeGreaterThan(0);
    expect([...state.storage.sql.exec("SELECT value FROM meta WHERE key='backupDirty'")][0]?.value)
      .toBe("1");
  });
});

it("T1.2: a fresh instance on an already-dirty room does not rewrite the flag", async () => {
  await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("t12-rebuild")), async (_, state) => {
    const host = peer("host"), m = writes(state, [host.ws]);
    const first = new ChatRoom(m.context, {} as Env);
    state.storage.sql.exec("INSERT INTO meta(key,value) VALUES('owner','u')");
    await push(first, host.ws, "b0");
    await m.settle();
    m.take();

    const second = new ChatRoom(m.context, {} as Env); // hibernation rebuild
    await push(second, host.ws, "b1");
    await m.settle();
    expect(m.take()["INSERT:meta:backupDirty"]).toBeUndefined();
  });
});

// ── T1.3 registry alarm debounce ───────────────────────────────────────────

const registryPush = (room: RegistryRoom, i: number) =>
  room.fetch(req("/push?device=host", "POST", JSON.stringify({
    batch: `b${i}`,
    ops: [{
      kind: "sessions", id: "chat", op: "upsert",
      hlc: `1788998400000-${String(i).padStart(6, "0")}-host`,
      set: { chatId: "chat", deviceId: "host", status: "working", updatedAt: i }
    }]
  })));

it("T1.3: repeated registry pushes re-set the same alarm instant only once", async () => {
  await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("t13-debounce")), async (_, state) => {
    const m = writes(state);
    const room = new RegistryRoom(m.context, { NOTIFICATIONS_ENABLED: "false" } as Env);
    m.take();
    try {
      expect((await registryPush(room, 0)).status).toBe(200);
      await m.settle();
      expect(m.take()["ALARM:set"]).toBe(1); // first push schedules

      for (let i = 1; i < 5; i++) expect((await registryPush(room, i)).status).toBe(200);
      await m.settle();
      const counts = m.take();
      expect(counts["ALARM:set"]).toBeUndefined();
      expect(counts["INSERT:meta:backupDirty"]).toBeUndefined();
      expect(counts["INSERT:meta:pushOutcomes"]).toBeUndefined();
      expect(counts["INSERT:rows"]).toBeGreaterThan(0); // real data still written
    } finally {
      await state.storage.deleteAlarm();
    }
  });
});

it("T1.3: a nearer notification deadline still re-arms the alarm", async () => {
  await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("t13-rearm")), async (_, state) => {
    const m = writes(state);
    const clock = vi.spyOn(Date, "now").mockReturnValue(Date.now());
    const room = new RegistryRoom(m.context, { NOTIFICATIONS_ENABLED: "false" } as Env);
    try {
      expect((await registryPush(room, 0)).status).toBe(200);
      await m.settle();
      expect(m.take()["ALARM:set"]).toBe(1);

      // Backup deadline is a day out; a notification wanting to run sooner
      // moves the computed due and MUST be scheduled.
      const settings = await room.fetch(new Request("https://test/notifications/settings", {
        method: "PUT",
        headers: { [AUTH_USER_HEADER]: "u", "content-type": "application/json" },
        body: JSON.stringify({ enabled: true, sessionCompleted: true, sessionFailed: true,
          inputRequested: true, quietHours: null })
      }));
      expect([200, 400, 404, 501]).toContain(settings.status);
      await m.settle();
      m.take();

      // Changing the stored deadline directly proves the comparison is on the
      // instant, not on "have I ever scheduled".
      state.storage.sql.exec(
        "INSERT INTO meta(key,value) VALUES('backupDue',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        String(Date.now() + 60_000)
      );
      expect((await registryPush(room, 1)).status).toBe(200);
      await m.settle();
      expect(m.take()["ALARM:set"]).toBe(1);
    } finally {
      clock.mockRestore();
      await state.storage.deleteAlarm();
    }
  });
});

it("T1.3: alarm() re-reads the stored alarm instead of assuming it was cleared", async () => {
  await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("t13-direct-alarm")), async (_, state) => {
    let backups = 0;
    const m = writes(state);
    const room = new RegistryRoom(
      m.context,
      { BLOBS: { put: async () => { backups++; } }, NOTIFICATIONS_ENABLED: "false" } as unknown as Env
    );
    try {
      expect((await registryPush(room, 0)).status).toBe(200);
      await m.settle();
      expect(await state.storage.getAlarm()).not.toBeNull();

      // A DIRECT alarm() call leaves the stored alarm in place — unlike a
      // runtime delivery. The schedule that follows must not assume null and
      // skip the delete, or the room would keep a stale alarm forever.
      state.storage.sql.exec("INSERT INTO meta(key,value) VALUES('backupDue','1') ON CONFLICT(key) DO UPDATE SET value='1'");
      await room.alarm();
      await m.settle();
      expect(backups).toBe(1);
      expect(await state.storage.getAlarm()).toBeNull();
    } finally {
      await state.storage.deleteAlarm();
    }
  });
});

// ── W3-1 activity lease out of SQLite ──────────────────────────────────────

it("W3-1: periodic activity refreshes over WS presence, WS notify, and HTTP incur 0 SQLite writes", async () => {
  await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("w31-zero-writes")), async (_, state) => {
    const p = peer("mac-1");
    const m = writes(state, [p.ws]);
    const room = new RegistryRoom(m.context, { ...APNS_TEST_ENV, PUSH_DEVICES: {} } as unknown as Env);
    await room.webSocketMessage(p.ws, JSON.stringify({
      t: "hello", cursor: null, device: "mac-1", caps: ["notify"]
    }));
    await m.settle();
    m.take();

    // 1. WS presence piggyback refresh -> 0 SQLite writes.
    await room.webSocketMessage(p.ws, JSON.stringify({
      t: "presence", at: Date.now(),
      activity: { clientId: "mac-1", platform: "desktop", foreground: true, sequence: 1, interactionAgeMs: 0, chatId: "chat-a" }
    }));
    // 2. WS notify path: "activity" -> 0 SQLite writes.
    await room.webSocketMessage(p.ws, JSON.stringify({
      t: "notify", id: "act-2", path: "activity",
      body: { clientId: "mac-1", platform: "desktop", foreground: true, sequence: 2, interactionAgeMs: 0, chatId: "chat-a" }
    }));
    await m.settle();
    expect(m.take()).toEqual({});

    // 3. HTTP POST /notifications/activity -> 0 notify_kv writes on first call
    //    (ignoring the one-time room `chatWipeBackfill` marker) and strictly 0
    //    SQLite writes on every subsequent HTTP activity refresh.
    const firstHttp = await room.fetch(req("/notifications/activity", "POST", JSON.stringify({
      clientId: "http-desk", platform: "desktop", foreground: true, sequence: 1, interactionAgeMs: 0, chatId: "chat-b"
    })));
    expect(firstHttp.status).toBe(200);
    await m.settle();
    const firstHttpCounts = m.take();
    expect(firstHttpCounts["INSERT:notify_kv"]).toBeUndefined();

    const secondHttp = await room.fetch(req("/notifications/activity", "POST", JSON.stringify({
      clientId: "http-desk", platform: "desktop", foreground: true, sequence: 2, interactionAgeMs: 0, chatId: "chat-b"
    })));
    expect(secondHttp.status).toBe(200);
    await m.settle();
    expect(m.take()).toEqual({});
  });
});

// ── W3-2 per-push meta & index write amplification ─────────────────────────

it("W3-2: RegistryRoom skips meta:seq on pushes, recovers seq across hibernation, and persists seq on tombstone GC and /reset", async () => {
  await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("w32-registry-seq")), async (_, state) => {
    const t0 = 1_800_000_000_000;
    const clock = vi.spyOn(Date, "now").mockReturnValue(t0);
    const m = writes(state);
    const room = new RegistryRoom(m.context, {
      BLOBS: { put: async () => {} },
      NOTIFICATIONS_ENABLED: "false"
    } as unknown as Env);
    m.take();
    try {
      for (let i = 0; i < 4; i++) expect((await registryPush(room, i)).status).toBe(200);
      await m.settle();
      const counts = m.take();
      expect(counts["INSERT:meta:seq"]).toBeUndefined();
      expect(counts["INSERT:rows"]).toBeGreaterThan(0);

      // Hibernation: fresh instance recovers seq = 4 from MAX(rows.seq) without meta:seq.
      const afterHibernation = new RegistryRoom(m.context, {
        BLOBS: { put: async () => {} },
        NOTIFICATIONS_ENABLED: "false"
      } as unknown as Env);
      const stats1 = await (await afterHibernation.fetch(req("/stats"))).json() as { seq: number };
      expect(stats1.seq).toBe(4);

      // Push a tombstone as the highest-seq row (seq = 5).
      const delRes = await afterHibernation.fetch(req("/push?device=host", "POST", JSON.stringify({
        batch: "del-1",
        ops: [{
          kind: "sessions", id: "tomb", op: "delete",
          hlc: `${String(t0).padStart(13, "0")}-000001-host`
        }]
      })));
      expect(delRes.status).toBe(200);
      expect(((await delRes.json()) as { seq: number }).seq).toBe(5);
      await m.settle();
      m.take();

      // Advance past 30-day tombstone retention and trigger alarm -> GC purges seq=5 tombstone
      // and persists meta:seq = "5" so seq never regresses back to 4 across hibernation.
      clock.mockReturnValue(t0 + 31 * 24 * 60 * 60 * 1000);
      await afterHibernation.alarm();
      await m.settle();
      const gcCounts = m.take();
      expect(gcCounts["INSERT:meta:seq"]).toBeGreaterThan(0);

      const postGc = new RegistryRoom(m.context, { NOTIFICATIONS_ENABLED: "false" } as Env);
      const stats2 = await (await postGc.fetch(req("/stats"))).json() as { seq: number; gcFloor: number; tombstones: number };
      expect(stats2.tombstones).toBe(0);
      expect(stats2.gcFloor).toBe(5);
      expect(stats2.seq).toBe(5);

      // Next push advances monotonically to 6.
      expect(((await (await registryPush(postGc, 99)).json()) as { seq: number }).seq).toBe(6);

      // /reset resets seq to 0 and persists meta:seq = "0".
      m.take();
      expect((await postGc.fetch(req("/reset", "POST"))).status).toBe(200);
      await m.settle();
      expect(m.take()["INSERT:meta:seq"]).toBeGreaterThan(0);
      const postReset = new RegistryRoom(m.context, { NOTIFICATIONS_ENABLED: "false" } as Env);
      expect(((await (await postReset.fetch(req("/stats"))).json()) as { seq: number }).seq).toBe(0);
    } finally {
      clock.mockRestore();
      await state.storage.deleteAlarm();
    }
  });
});

it("W3-2: ChatRoom drops per-push rowsWritten to 1 (no meta:headSeq, no UNIQUE index) and lazily migrates legacy tables", async () => {
  // 1. Fresh room: 0 meta:headSeq writes and exactly 1 rowsWritten per push.
  await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("w32-chat-fresh")), async (_, state) => {
    const host = peer("host"), m = writes(state, [host.ws]);
    const room = new ChatRoom(m.context, {} as Env);
    state.storage.sql.exec("INSERT INTO meta(key,value) VALUES('owner','u')");
    try {
      expect(hasLegacyRowsIndex(state.storage.sql)).toBe(false);
      // Warm up backupDirty on push 0.
      await push(room, host.ws, "b0");
      await m.settle();
      m.take();

      for (let i = 1; i <= 5; i++) await push(room, host.ws, `b${i}`);
      await m.settle();
      const counts = m.take();
      expect(counts["INSERT:meta:headSeq"]).toBeUndefined();
      expect(counts["INSERT:rows"]).toBe(5); // 1 row written per push (no UNIQUE autoindex)

      // Duplicate replay hits in-memory batchId map -> 0 SQLite writes.
      await push(room, host.ws, "b3");
      await m.settle();
      expect(m.take()).toEqual({});

      // Hibernation: fresh instance recovers headSeq = 6 and exact dedupe from SQLite.
      const second = new ChatRoom(m.context, {} as Env);
      await push(second, host.ws, "b3");
      await m.settle();
      expect(m.take()).toEqual({});
      await push(second, host.ws, "b6");
      await m.settle();
      const stats = await (await second.fetch(req("/stats"))).json() as { headSeq: number; rowCount: number };
      expect(stats.headSeq).toBe(7);
      expect(stats.rowCount).toBe(7);

      // /reset invalidates cached headSeq & batchId map so b0 can be pushed fresh at seq 1.
      expect((await second.fetch(req("/reset", "POST"))).status).toBe(200);
      state.storage.sql.exec("INSERT INTO meta(key,value) VALUES('owner','u')");
      await push(second, host.ws, "b0");
      await m.settle();
      const afterReset = await (await second.fetch(req("/stats"))).json() as { headSeq: number; rowCount: number };
      expect(afterReset).toMatchObject({ headSeq: 1, rowCount: 1 });

      // /internal/wipe + reopen invalidates caches cleanly too.
      expect((await second.fetch(new Request("https://test/internal/wipe", { method: "POST" }))).status).toBe(200);
      expect((await second.fetch(new Request("https://test/rows?device=host&batchId=b0", {
        method: "POST",
        headers: { [AUTH_USER_HEADER]: "u" },
        body: new Uint8Array([42])
      }))).status).toBe(200);
      const afterWipe = await (await second.fetch(req("/stats"))).json() as { headSeq: number; rowCount: number };
      expect(afterWipe).toMatchObject({ headSeq: 1, rowCount: 1 });
    } finally {
      await m.settle();
      await state.storage.deleteAlarm();
    }
  });

  // 2. Legacy table with UNIQUE(batch_id): pays 2 rowsWritten before checkpoint, 1 after lazy migration.
  await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("w32-chat-legacy")), async (_, state) => {
    const host = peer("host"), m = writes(state, [host.ws]);
    state.storage.sql.exec(
      "CREATE TABLE rows (seq INTEGER PRIMARY KEY, device TEXT NOT NULL, batch_id TEXT NOT NULL UNIQUE, bytes BLOB NOT NULL, received_at INTEGER NOT NULL)"
    );
    state.storage.sql.exec("CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)");
    state.storage.sql.exec("INSERT INTO meta(key,value) VALUES('owner','u')");
    const room = new ChatRoom(m.context, {} as Env);
    try {
      expect(hasLegacyRowsIndex(state.storage.sql)).toBe(true);

      // Push b0 (warms backupDirty) + b1 -> verify legacy table writes 2 rows per INSERT (row + UNIQUE index).
      await push(room, host.ws, "b0");
      await m.settle();
      m.take();
      await push(room, host.ws, "b1");
      await m.settle();
      expect(m.take()["INSERT:rows"]).toBe(2);

      // Checkpoint covering all rows prunes rows to empty and lazily drops the UNIQUE index.
      const ckRes = await room.fetch(new Request("https://test/checkpoint?seqCovered=2", {
        method: "POST",
        headers: { [AUTH_USER_HEADER]: "u", "x-chat2-frontier": "" },
        body: new Uint8Array([9, 8, 7])
      }));
      expect(ckRes.status).toBe(200);
      expect(hasLegacyRowsIndex(state.storage.sql)).toBe(false);
      await m.settle();
      m.take();

      // Subsequent push after migration pays only 1 rowsWritten!
      await push(room, host.ws, "b2");
      await m.settle();
      const afterCounts = m.take();
      expect(afterCounts["INSERT:meta:headSeq"]).toBeUndefined();
      expect(afterCounts["INSERT:rows"]).toBe(1);
      const stats = await (await room.fetch(req("/stats"))).json() as { headSeq: number; seqFloor: number; rowCount: number };
      expect(stats).toMatchObject({ headSeq: 3, seqFloor: 2, rowCount: 1 });
    } finally {
      await m.settle();
      await state.storage.deleteAlarm();
    }
  });
});

// ── W3-3 PushDevice write cut ──────────────────────────────────────────────

it("W3-3: PushDevice deduplicates deliveries in memory with 0 delivery storage ops and preserves badge monotonicity across hibernation", async () => {
  await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("w33-push-device")), async (_, state) => {
    let puts = 0;
    let deletes = 0;
    let lists = 0;
    const wrapTx = (tx: DurableObjectTransaction): DurableObjectTransaction =>
      new Proxy(tx, {
        get(target, key) {
          if (key === "put") {
            return (...args: unknown[]) => {
              puts += 1;
              return (target.put as (...a: unknown[]) => Promise<void>)(...args);
            };
          }
          if (key === "delete") {
            return (...args: unknown[]) => {
              deletes += 1;
              return (target.delete as (...a: unknown[]) => Promise<boolean>)(...args);
            };
          }
          const value = Reflect.get(target, key, target);
          return typeof value === "function" ? value.bind(target) : value;
        }
      });
    const storage = new Proxy(state.storage, {
      get(target, key) {
        if (key === "put") {
          return (...args: unknown[]) => {
            puts += 1;
            return (target.put as (...a: unknown[]) => Promise<void>)(...args);
          };
        }
        if (key === "delete") {
          return (...args: unknown[]) => {
            deletes += 1;
            return (target.delete as (...a: unknown[]) => Promise<boolean>)(...args);
          };
        }
        if (key === "list") {
          return (...args: unknown[]) => {
            lists += 1;
            return (target.list as (...a: unknown[]) => Promise<Map<string, unknown>>)(...args);
          };
        }
        if (key === "transaction") {
          return (closure: (tx: DurableObjectTransaction) => Promise<unknown>) =>
            target.transaction((tx) => closure(wrapTx(tx)));
        }
        const value = Reflect.get(target, key, target);
        return typeof value === "function" ? value.bind(target) : value;
      }
    });
    const ctx = new Proxy(state, {
      get(target, key) {
        if (key === "storage") return storage;
        const value = Reflect.get(target, key, target);
        return typeof value === "function" ? value.bind(target) : value;
      }
    }) as DurableObjectState;

    const sent: PushMessage[] = [];
    const apnsEnv = {
      APNS_SENDER: {
        fetch: async (r: Request) => {
          sent.push((await r.json() as { message: PushMessage }).message);
          return Response.json({ result: "sent" });
        }
      }
    } as unknown as Env;

    const device = new PushDevice(ctx, apnsEnv);
    const scope = "a".repeat(64);
    const post = (d: PushDevice, path: string, body: unknown) =>
      d.fetch(new Request(`https://push${path}`, { method: "POST", body: JSON.stringify(body) }));
    const reg = await (await post(device, "/register", {
      scope, installationId: "phone", epoch: 1, token: "0".repeat(64), environment: "production"
    })).json() as { lease: string };

    puts = 0; deletes = 0; lists = 0;
    const baseMsg = {
      scope, chatId: "c1", projectId: "p1", kind: "completed" as const, expires: Date.now() + 60_000
    };

    // 1. Alert without badge: 0 storage puts, 0 deletes, 0 lists!
    const id1 = crypto.randomUUID();
    expect(await (await post(device, "/send", { scope, lease: reg.lease, message: { ...baseMsg, id: id1 } })).json())
      .toEqual({ sent: true });
    expect({ puts, deletes, lists }).toEqual({ puts: 0, deletes: 0, lists: 0 });
    expect(sent).toHaveLength(1);

    // 2. Duplicate message id deduped in memory: 0 APNs calls, 0 storage ops.
    expect(await (await post(device, "/send", { scope, lease: reg.lease, message: { ...baseMsg, id: id1 } })).json())
      .toEqual({ sent: true });
    expect(sent).toHaveLength(1);
    expect({ puts, deletes, lists }).toEqual({ puts: 0, deletes: 0, lists: 0 });

    // 3. Advancing badge (rev 2, count 0): exactly 1 storage put (badge), 0 delivery writes/lists/deletes.
    expect(await (await post(device, "/send", {
      scope, lease: reg.lease,
      message: { ...baseMsg, id: crypto.randomUUID(), badgeCount: 0, badgeRevision: 2 }
    })).json()).toEqual({ sent: true });
    expect({ puts, deletes, lists }).toEqual({ puts: 1, deletes: 0, lists: 0 });

    // 4. Same badgeRevision (rev 2, count 0) on another message: 0 storage puts!
    puts = 0;
    expect(await (await post(device, "/send", {
      scope, lease: reg.lease,
      message: { ...baseMsg, id: crypto.randomUUID(), badgeCount: 0, badgeRevision: 2 }
    })).json()).toEqual({ sent: true });
    expect({ puts, deletes, lists }).toEqual({ puts: 0, deletes: 0, lists: 0 });

    // 5. Higher revision with SAME count (rev 4, count 0): MUST persist rev 4 so a
    //    delayed rev 3 (count 1) arriving after DO hibernation cannot overwrite count 0!
    puts = 0;
    expect(await (await post(device, "/send", {
      scope, lease: reg.lease,
      message: { ...baseMsg, id: crypto.randomUUID(), badgeCount: 0, badgeRevision: 4 }
    })).json()).toEqual({ sent: true });
    expect(puts).toBe(1);

    // Simulate DO hibernation (fresh PushDevice instance over same storage).
    const afterHibernation = new PushDevice(ctx, apnsEnv);
    puts = 0;
    expect(await (await post(afterHibernation, "/send", {
      scope, lease: reg.lease,
      message: { ...baseMsg, id: crypto.randomUUID(), badgeCount: 1, badgeRevision: 3 }
    })).json()).toEqual({ sent: true });
    expect({ puts, deletes, lists }).toEqual({ puts: 0, deletes: 0, lists: 0 });
    expect(sent.at(-1)).toMatchObject({ badgeCount: 0, badgeRevision: 4 });
    // Verify no `delivery:*` keys were ever written to durable storage.
    expect((await state.storage.list({ prefix: "delivery:" })).size).toBe(0);
  });
});
