/**
 * Deleted chats' cloud data (docs/design/cloud-delete.md), on real workerd:
 * a RegistryRoom on real DO SQLite, real ChatRoom DOs reached by the same
 * `idFromName("chat2/{chatId}")` routing as the Worker, and a real R2 bucket.
 */
import { env, runInDurableObject } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import { chatR2Keys, CHAT_WIPE_PATH, wipeChatRoom } from "../../src/chat/chat-wipe";
import { AUTH_USER_HEADER, type Env } from "../../src/env";
import type { ChatWipes } from "../../src/registry/chat-wipes";
import { encodeHlc, type Op } from "../../src/registry/registry-core";
import { RegistryRoom } from "../../src/registry/registry-room";
import { envelope } from "./e2e-support";

const USER = "user-a";
const GRACE = 60_000;
const DAY = 24 * 60 * 60 * 1000;

let counter = 0;
const hlc = (ms: number) => encodeHlc(ms, counter++ % 1_000_000, "dev1");
const upsertChat = (id: string, ms: number, fields: Record<string, unknown> = {}): Op =>
  ({ kind: "chats", id, op: "upsert", set: { id, deviceId: "dev1", ...fields } as Op["set"], hlc: hlc(ms) });
const deleteChat = (id: string, ms: number): Op[] => {
  const at = hlc(ms);
  return [{ kind: "chats", id, op: "delete", hlc: at }, { kind: "sessions", id, op: "delete", hlc: at }];
};

const chatStub = (chatId: string) => env.CHAT_ROOMS.get(env.CHAT_ROOMS.idFromName(`chat2/${chatId}`));
const doId = (chatId: string) => env.CHAT_ROOMS.idFromName(`chat2/${chatId}`).toString();

/** A ChatRoom with log rows, a sidecar blob and an armed backup alarm. */
async function seedChatRoom(chatId: string, owner = USER): Promise<void> {
  const headers = { [AUTH_USER_HEADER]: owner };
  for (let i = 0; i < 2; i++) {
    const pushed = await chatStub(chatId).fetch(`https://chat/rows?device=dev1&batchId=${chatId}-b${i}`,
      { method: "POST", headers, body: new Uint8Array([1, 2, 3, i]) });
    expect(pushed.status).toBe(200);
  }
  const tail = await chatStub(chatId).fetch("https://chat/tail",
    { method: "PUT", headers: { ...headers, "content-type": "application/json" }, body: "{\"tail\":true}" });
  expect(tail.status).toBe(200);
}

/** An encrypted chat's room (docs/design/e2e-chats.md §5.1). */
const e2e1Stub = (chatId: string) => env.CHAT_ROOMS.get(env.CHAT_ROOMS.idFromName(`e2e1/${chatId}`));
const e2e1DoId = (chatId: string) => env.CHAT_ROOMS.idFromName(`e2e1/${chatId}`).toString();

/** An `e2e1` room with two sealed rows (claimed as the route does). */
async function seedE2e1Room(chatId: string, owner = USER): Promise<void> {
  for (let i = 0; i < 2; i++) {
    const pushed = await e2e1Stub(chatId).fetch(`https://chat/rows?device=dev1&batchId=${chatId}-e${i}&mode=e2e1`,
      { method: "POST", headers: { [AUTH_USER_HEADER]: owner }, body: envelope("row") });
    expect(pushed.status).toBe(200);
  }
}

/** What a ChatRoom holds, read inside it. */
async function chatRoomState(chatId: string, stub = chatStub(chatId)) {
  return runInDurableObject(stub, async (_instance, state) => {
    const tables = new Set([...state.storage.sql.exec("SELECT name FROM sqlite_master WHERE type = 'table'")]
      .map((raw) => raw.name as string));
    const count = (table: string) =>
      tables.has(table) ? ([...state.storage.sql.exec(`SELECT COUNT(*) AS n FROM ${table}`)][0]?.n as number) : 0;
    return { rows: count("rows"), meta: count("meta"), blobs: count("blobs"), alarm: await state.storage.getAlarm() };
  });
}

/** Per-chat R2 objects plus the same families for other chats/users. */
async function seedR2(chatId: string): Promise<string[]> {
  const keys = [
    chatR2Keys.backup(doId(chatId)),
    chatR2Keys.legacyBackup(chatId),
    `blob/${USER}/${chatId}/tool-1`,
    `blob/${USER}/${chatId}/tool-1.diff`
  ];
  for (const key of keys) await env.BLOBS.put(key, "x");
  return keys;
}
async function seedOtherR2(chatId: string): Promise<string[]> {
  const keys = [`blob/${USER}/${chatId}x/tool-1`, `blob/other-user/${chatId}/tool-1`, chatR2Keys.backup(doId(`${chatId}-other`))];
  for (const key of keys) await env.BLOBS.put(key, "x");
  return keys;
}
const present = async (keys: string[]) => (await Promise.all(keys.map((key) => env.BLOBS.head(key)))).map((o) => o !== null);

interface Harness {
  room: RegistryRoom;
  wipes: ChatWipes;
  state: DurableObjectState;
  push: (ops: Op[]) => Promise<Response>;
  alarm: () => Promise<void>;
  at: (ms: number) => void;
  entry: (chatId: string) => Record<string, unknown> | undefined;
  row: (kind: string, id: string) => Record<string, unknown> | undefined;
}

let clock: ReturnType<typeof vi.spyOn> | undefined;
afterEach(() => {
  clock?.mockRestore();
  clock = undefined;
});

/** A RegistryRoom over a fresh TEST_LOG DO, with the real CHAT_ROOMS and
 * BLOBS bindings and a short grace. */
async function withRoom(name: string, body: (h: Harness) => Promise<void>, extra: Partial<Env> = {}): Promise<void> {
  const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName(name));
  await runInDurableObject(stub, async (_instance, state) => {
    const room = new RegistryRoom(state, { ...env, CHAT_WIPE_GRACE_MS: String(GRACE), ...extra } as unknown as Env);
    const internals = room as unknown as { wipes: ChatWipes; alarmScheduling: Promise<void> };
    clock = vi.spyOn(Date, "now");
    const h: Harness = {
      room,
      wipes: internals.wipes,
      state,
      push: async (ops) => {
        const response = await room.fetch(new Request("https://registry/push?device=dev1", {
          method: "POST",
          headers: { [AUTH_USER_HEADER]: USER, "content-type": "application/json" },
          body: JSON.stringify({ batch: crypto.randomUUID(), ops })
        }));
        await internals.alarmScheduling;
        return response;
      },
      alarm: async () => {
        await room.alarm();
        await internals.alarmScheduling;
      },
      at: (ms) => clock!.mockReturnValue(ms),
      entry: (chatId) => [...state.storage.sql.exec("SELECT * FROM chat_wipes WHERE chat_id = ?", chatId)][0],
      row: (kind, id) => [...state.storage.sql.exec("SELECT * FROM rows WHERE kind = ? AND id = ?", kind, id)][0]
    };
    await body(h);
  });
}

describe("deleted chats' cloud data", () => {
  it("wipes the ChatRoom, its R2 objects and its notification state once the grace has passed", async () => {
    const chat = "wipe-basic";
    await seedChatRoom(chat);
    const own = await seedR2(chat);
    const others = await seedOtherR2(chat);
    await withRoom("cloud-delete-basic", async (h) => {
      const t0 = Date.now();
      h.at(t0);
      expect((await h.push([upsertChat(chat, t0)])).status).toBe(200);
      h.state.storage.sql.exec("INSERT INTO notify_kv(key,value) VALUES (?, '\"r\"'), (?, '\"s\"'), ('run:keep', '\"k\"')",
        `run:${chat}`, `eventStatus:${chat}`);
      h.state.storage.sql.exec("INSERT INTO notify_unread(chat_id,value) VALUES (?, '{}')", chat);
      expect((await h.push(deleteChat(chat, t0 + 1))).status).toBe(200);
      expect(h.entry(chat)).toMatchObject({ state: "pending", user_id: USER, due: t0 + GRACE, attempts: 0 });
      expect(await h.state.storage.getAlarm()).toBe(t0 + GRACE);

      // Before the grace: nothing happens.
      h.at(t0 + GRACE - 1);
      await h.alarm();
      expect(h.entry(chat)?.state).toBe("pending");
      expect((await chatRoomState(chat)).rows).toBe(2);

      h.at(t0 + GRACE);
      await h.alarm();
      expect(h.entry(chat)).toMatchObject({ state: "wiped", room_done: 1, room_owner: USER, done_at: t0 + GRACE });
      expect(await chatRoomState(chat)).toEqual({ rows: 0, meta: 0, blobs: 0, alarm: null });
      expect(await present(own)).toEqual(own.map(() => false));
      expect(await present(others)).toEqual(others.map(() => true));
      const kv = [...h.state.storage.sql.exec("SELECT key FROM notify_kv WHERE key LIKE 'run:%' OR key LIKE 'eventStatus:%'")]
        .map((raw) => raw.key);
      expect(kv).toEqual(["run:keep"]);
      expect([...h.state.storage.sql.exec("SELECT * FROM notify_unread")]).toHaveLength(0);
      const stats = await (await h.room.fetch(new Request("https://registry/stats", { headers: { [AUTH_USER_HEADER]: USER } }))).json();
      expect(stats).toMatchObject({ chatWipes: { pending: 0, wiped: 1, failed: 0, skipped: 0, nextDue: null } });
    });
  });

  it("a late write within the grace can't revive the chat: the wipe still runs", async () => {
    const chat = "wipe-revived";
    await seedChatRoom(chat);
    const own = await seedR2(chat);
    await withRoom("cloud-delete-revive", async (h) => {
      const t0 = Date.now();
      h.at(t0);
      await h.push([upsertChat(chat, t0)]);
      await h.push(deleteChat(chat, t0 + 1));
      expect(h.entry(chat)?.state).toBe("pending");
      // A late claim / run write from a device that hadn't heard of the
      // delete: an upsert newer than the tombstone. A chat's tombstone is
      // final (FINAL_TOMBSTONE_KINDS): the row stays deleted.
      h.at(t0 + 1000);
      await h.push([upsertChat(chat, t0 + 1000)]);
      const row = [...h.state.storage.sql.exec("SELECT deleted FROM rows WHERE kind = 'chats' AND id = ?", chat)];
      expect(row).toEqual([{ deleted: 1 }]);
      expect(h.entry(chat)?.state).toBe("pending");
      h.at(t0 + GRACE);
      await h.alarm();
      expect(h.entry(chat)).toMatchObject({ state: "wiped" });
      expect((await chatRoomState(chat)).rows).toBe(0);
      expect(await present(own)).toEqual(own.map(() => false));
    });
  });

  it("re-checks the row right before wiping: a revive the entry missed still wins", async () => {
    const chat = "wipe-recheck";
    await seedChatRoom(chat);
    await withRoom("cloud-delete-recheck", async (h) => {
      const t0 = Date.now();
      h.at(t0);
      await h.push([upsertChat(chat, t0)]);
      await h.push(deleteChat(chat, t0 + 1));
      // Revive behind the entry's back (as if its cancel had been lost).
      h.state.storage.sql.exec("UPDATE rows SET deleted = 0, fields = '{\"id\":\"x\"}' WHERE kind = 'chats' AND id = ?", chat);
      h.at(t0 + GRACE);
      await h.alarm();
      expect(h.entry(chat)).toBeUndefined();
      expect((await chatRoomState(chat)).rows).toBe(2);
    });
  });

  it("never touches a room another user owns", async () => {
    const chat = "wipe-foreign";
    await seedChatRoom(chat, "user-b");
    const legacy = chatR2Keys.legacyBackup(chat);
    const backup = chatR2Keys.backup(doId(chat));
    await env.BLOBS.put(legacy, "theirs");
    await env.BLOBS.put(backup, "theirs");
    await withRoom("cloud-delete-foreign", async (h) => {
      const t0 = Date.now();
      h.at(t0);
      // user-a's registry names user-b's chat id and deletes it.
      await h.push([upsertChat(chat, t0)]);
      await h.push(deleteChat(chat, t0 + 1));
      h.at(t0 + GRACE);
      await h.alarm();
      expect(h.entry(chat)).toMatchObject({ state: "skipped", last_error: "foreign room" });
      const state = await chatRoomState(chat);
      expect(state.rows).toBe(2);
      expect(state.alarm).not.toBeNull();
      expect(await present([legacy, backup])).toEqual([true, true]);
    });
  });

  it("refuses the internal wipe from anything carrying the Worker's user header", async () => {
    const chat = "wipe-client";
    await seedChatRoom(chat);
    const asClient = await chatStub(chat).fetch(`https://chat${CHAT_WIPE_PATH}`,
      { method: "POST", headers: { [AUTH_USER_HEADER]: USER } });
    expect(asClient.status).toBe(404);
    expect((await chatRoomState(chat)).rows).toBe(2);
    // The Worker-internal call works, and a second one is a no-op.
    const id = env.CHAT_ROOMS.idFromName(`chat2/${chat}`);
    expect(await wipeChatRoom(env.CHAT_ROOMS, id, USER)).toEqual({ ok: true, owner: USER });
    expect(await wipeChatRoom(env.CHAT_ROOMS, id, USER)).toEqual({ ok: true, owner: null });
    expect(await chatRoomState(chat)).toEqual({ rows: 0, meta: 0, blobs: 0, alarm: null });
    // A straggler dialing the deleted chat gets a working (empty) room.
    const stats = await chatStub(chat).fetch("https://chat/rows?after=0", { headers: { [AUTH_USER_HEADER]: USER } });
    expect(stats.status).toBe(200);
  });

  it("retries a failed wipe with backoff and finishes it", async () => {
    const chat = "wipe-retry";
    await seedChatRoom(chat);
    const own = await seedR2(chat);
    await withRoom("cloud-delete-retry", async (h) => {
      const t0 = Date.now();
      h.at(t0);
      await h.push([upsertChat(chat, t0)]);
      await h.push(deleteChat(chat, t0 + 1));
      const realRoom = h.wipes.wipeRoom;
      const realR2 = h.wipes.deleteR2;
      let roomCalls = 0;
      let r2Calls = 0;
      h.wipes.wipeRoom = async (...args) => {
        roomCalls++;
        return roomCalls === 1 ? { ok: false, foreign: false, error: "injected" } : realRoom(...args);
      };
      h.wipes.deleteR2 = async (...args) => {
        r2Calls++;
        if (r2Calls === 1) throw new Error("injected r2");
        return realR2(...args);
      };

      // Attempt 1: the room call fails → retry in 15 min.
      h.at(t0 + GRACE);
      await h.alarm();
      expect(h.entry(chat)).toMatchObject({ state: "pending", attempts: 1, room_done: 0, due: t0 + GRACE + 15 * 60_000 });
      expect(await h.state.storage.getAlarm()).toBe(t0 + GRACE + 15 * 60_000);
      expect((await chatRoomState(chat)).rows).toBe(2);

      // Attempt 2: room wiped, R2 fails → retry in 1 h, room not wiped again.
      h.at(t0 + GRACE + 15 * 60_000);
      await h.alarm();
      expect(h.entry(chat)).toMatchObject({ state: "pending", attempts: 2, room_done: 1, last_error: "Error: injected r2" });
      expect((await chatRoomState(chat)).rows).toBe(0);
      expect(await present(own)).toEqual(own.map(() => true));

      h.at(t0 + GRACE + 75 * 60_000);
      await h.alarm();
      expect(h.entry(chat)).toMatchObject({ state: "wiped", attempts: 2 });
      expect(roomCalls).toBe(2);
      expect(r2Calls).toBe(2);
      expect(await present(own)).toEqual(own.map(() => false));
    });
  });

  it("gives up after the bounded attempts", async () => {
    await withRoom("cloud-delete-give-up", async (h) => {
      const chat = "wipe-give-up";
      let t = Date.now();
      h.at(t);
      await h.push([upsertChat(chat, t)]);
      await h.push(deleteChat(chat, t + 1));
      let calls = 0;
      h.wipes.wipeRoom = async () => {
        calls++;
        return { ok: false, foreign: false, error: "down" };
      };
      for (let i = 0; i < 20 && h.entry(chat)?.state === "pending"; i++) {
        t = Number(h.entry(chat)!.due);
        h.at(t);
        await h.alarm();
      }
      expect(h.entry(chat)).toMatchObject({ state: "failed", attempts: 8 });
      expect(calls).toBe(8);
      expect(h.wipes.nextDue()).toBeUndefined();
    });
  });

  it("never repeats a finished wipe, even when the tombstone is pushed again", async () => {
    const chat = "wipe-once";
    await seedChatRoom(chat);
    await withRoom("cloud-delete-once", async (h) => {
      const t0 = Date.now();
      h.at(t0);
      await h.push([upsertChat(chat, t0)]);
      const tombstone = deleteChat(chat, t0 + 1);
      await h.push(tombstone);
      let calls = 0;
      const real = h.wipes.wipeRoom;
      h.wipes.wipeRoom = (...args) => {
        calls++;
        return real(...args);
      };
      h.at(t0 + GRACE);
      await h.alarm();
      expect(h.entry(chat)?.state).toBe("wiped");
      // The row disappears (tombstone GC / registry reset) and a client
      // re-seeds the same tombstone onto the missing row.
      h.state.storage.sql.exec("DELETE FROM rows WHERE id = ?", chat);
      await h.push(tombstone);
      expect(h.row("chats", chat)?.deleted).toBe(1);
      h.at(t0 + 5 * GRACE);
      await h.alarm();
      expect(h.entry(chat)?.state).toBe("wiped");
      expect(calls).toBe(1);
    });
  });

  it("keeps a pending wipe through the 30-day tombstone GC and still runs it", async () => {
    const chat = "wipe-after-gc";
    await seedChatRoom(chat);
    // Grace longer than the tombstone retention: the row is purged first.
    await withRoom("cloud-delete-gc", async (h) => {
      const t0 = Date.now();
      h.at(t0);
      await h.push([upsertChat(chat, t0)]);
      await h.push(deleteChat(chat, t0 + 1));
      h.at(t0 + 30 * DAY + 1000);
      await h.alarm(); // backup due → tombstone GC
      expect(h.row("chats", chat)).toBeUndefined();
      expect(h.entry(chat)?.state).toBe("pending");
      expect((await chatRoomState(chat)).rows).toBe(2);
      h.at(t0 + 31 * DAY);
      await h.alarm();
      expect(h.entry(chat)?.state).toBe("wiped");
      expect((await chatRoomState(chat)).rows).toBe(0);
    }, { CHAT_WIPE_GRACE_MS: String(31 * DAY) });
  });

  it("deletes a deleted parent's live children, then wipes them after their own grace", async () => {
    const parent = "wipe-parent";
    const child = "wipe-child";
    const grandchild = "wipe-grandchild";
    for (const chat of [parent, child, grandchild]) await seedChatRoom(chat);
    await withRoom("cloud-delete-children", async (h) => {
      const t0 = Date.now();
      h.at(t0);
      await h.push([
        upsertChat(parent, t0),
        upsertChat(child, t0, { child: { parentChatId: parent, agent: "a" } }),
        upsertChat(grandchild, t0, { child: { parentChatId: child, agent: "a" } }),
        { kind: "sessions", id: child, op: "upsert", set: { status: "idle", deviceId: "dev1" }, hlc: hlc(t0) }
      ]);
      // Deleted on a client that cascades no child.
      await h.push(deleteChat(parent, t0 + 1));
      h.at(t0 + GRACE);
      await h.alarm();
      expect(h.entry(parent)?.state).toBe("wiped");
      expect(h.row("chats", child)).toMatchObject({ deleted: 1 });
      expect(String(h.row("chats", child)?.del_hlc)).toMatch(/-edge$/);
      expect(h.row("sessions", child)).toMatchObject({ deleted: 1 });
      expect(h.entry(child)).toMatchObject({ state: "pending", due: t0 + 2 * GRACE });
      expect((await chatRoomState(child)).rows).toBe(2);
      expect(h.row("chats", grandchild)).toMatchObject({ deleted: 0 });

      h.at(t0 + 2 * GRACE);
      await h.alarm();
      expect(h.entry(child)?.state).toBe("wiped");
      expect((await chatRoomState(child)).rows).toBe(0);
      expect(h.entry(grandchild)).toMatchObject({ state: "pending" });
      h.at(t0 + 3 * GRACE);
      await h.alarm();
      expect(h.entry(grandchild)?.state).toBe("wiped");
      expect((await chatRoomState(grandchild)).rows).toBe(0);
    });
  });

  it("queues chats deleted before the wipe shipped, once", async () => {
    const chat = "wipe-backfill";
    await seedChatRoom(chat);
    await withRoom("cloud-delete-backfill", async (h) => {
      const t0 = Date.now();
      h.at(t0);
      // A tombstone already in the table, with no entry.
      h.state.storage.sql.exec(
        "INSERT INTO rows (kind, id, seq, deleted, del_hlc, fields, clocks) VALUES ('chats', ?, 1, 1, ?, '{}', '{}')",
        chat, hlc(t0 - DAY)
      );
      h.state.storage.sql.exec("INSERT INTO meta (key, value) VALUES ('seq', '1')");
      const statsReq = () => h.room.fetch(new Request("https://registry/stats", { headers: { [AUTH_USER_HEADER]: USER } }));
      await statsReq();
      expect(h.entry(chat)).toMatchObject({ state: "pending", user_id: USER, due: t0 + GRACE });
      await (h.room as unknown as { alarmScheduling: Promise<void> }).alarmScheduling;
      expect(await h.state.storage.getAlarm()).toBe(t0 + GRACE);
      h.at(t0 + GRACE);
      await h.alarm();
      expect(h.entry(chat)?.state).toBe("wiped");
      expect((await chatRoomState(chat)).rows).toBe(0);
    });
  });

  it("queues but never runs wipes while CHAT_WIPE_DISABLED is set", async () => {
    const chat = "wipe-disabled";
    await seedChatRoom(chat);
    await withRoom("cloud-delete-disabled", async (h) => {
      const t0 = Date.now();
      h.at(t0);
      await h.push([upsertChat(chat, t0)]);
      await h.push(deleteChat(chat, t0 + 1));
      expect(h.entry(chat)?.state).toBe("pending");
      h.at(t0 + 2 * GRACE);
      await h.alarm();
      expect(h.entry(chat)?.state).toBe("pending");
      expect((await chatRoomState(chat)).rows).toBe(2);
    }, { CHAT_WIPE_DISABLED: "true" });
  });
  it("wipes both rooms of an encrypted chat, its stub and its e2e1 room, and both backups", async () => {
    const chat = "wipe-encrypted";
    await seedChatRoom(chat);
    const stubbed = await chatStub(chat).fetch(`https://chat/stub?chatId=${chat}`,
      { method: "POST", headers: { [AUTH_USER_HEADER]: USER, "x-chat2-frontier": "" }, body: "stub" });
    expect(stubbed.status).toBe(200);
    await seedE2e1Room(chat);
    const own = [...await seedR2(chat), chatR2Keys.backup(e2e1DoId(chat))];
    await env.BLOBS.put(chatR2Keys.backup(e2e1DoId(chat)), "sealed");
    const others = await seedOtherR2(chat);
    await withRoom("cloud-delete-encrypted", async (h) => {
      const t0 = Date.now();
      h.at(t0);
      await h.push([upsertChat(chat, t0, { e2e: { v: 1, state: "on", keys: [{ id: "8c1f0a77d2e94b30", ak: 1, wrap: "x" }], since: t0 } })]);
      await h.push(deleteChat(chat, t0 + 1));
      // The tombstone already dropped the chat's key wraps (its `e2e` field).
      expect(JSON.parse(String(h.row("chats", chat)?.fields))).toEqual({});
      h.at(t0 + GRACE);
      await h.alarm();
      expect(h.entry(chat)).toMatchObject({ state: "wiped", room_owner: USER, rooms: "[\"chat2\",\"e2e1\"]" });
      expect(await chatRoomState(chat)).toEqual({ rows: 0, meta: 0, blobs: 0, alarm: null });
      expect(await chatRoomState(chat, e2e1Stub(chat))).toEqual({ rows: 0, meta: 0, blobs: 0, alarm: null });
      expect(await present(own)).toEqual(own.map(() => false));
      expect(await present(others)).toEqual(others.map(() => true));
    });
  });

  it("leaves another user's e2e1 room and its backup alone, and wipes our own room of that chat", async () => {
    const chat = "wipe-encrypted-foreign";
    await seedChatRoom(chat);
    await seedE2e1Room(chat, "user-b");
    const theirs = chatR2Keys.backup(e2e1DoId(chat));
    await env.BLOBS.put(theirs, "theirs");
    const own = await seedR2(chat);
    await withRoom("cloud-delete-encrypted-foreign", async (h) => {
      const t0 = Date.now();
      h.at(t0);
      await h.push([upsertChat(chat, t0)]);
      await h.push(deleteChat(chat, t0 + 1));
      h.at(t0 + GRACE);
      await h.alarm();
      expect(h.entry(chat)).toMatchObject({ state: "wiped", rooms: "[\"chat2\"]" });
      expect((await chatRoomState(chat)).rows).toBe(0);
      expect((await chatRoomState(chat, e2e1Stub(chat))).rows).toBe(2);
      expect(await present(own)).toEqual(own.map(() => false));
      expect(await present([theirs])).toEqual([true]);
    });
  });

  it("an e2e1 room alone (no chat2 room) is wiped too", async () => {
    const chat = "wipe-e2e1-only";
    await seedE2e1Room(chat);
    await withRoom("cloud-delete-e2e1-only", async (h) => {
      const t0 = Date.now();
      h.at(t0);
      await h.push([upsertChat(chat, t0)]);
      await h.push(deleteChat(chat, t0 + 1));
      h.at(t0 + GRACE);
      await h.alarm();
      // The chat2 room was never claimed: `room_owner` is null, so the retired
      // s2 backup (which carries no user) is not ours to delete.
      expect(h.entry(chat)).toMatchObject({ state: "wiped", room_owner: null });
      expect((await chatRoomState(chat, e2e1Stub(chat))).rows).toBe(0);
    });
  });
});
