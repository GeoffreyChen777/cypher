/**
 * W3-1: Ephemeral viewport activity leases live in WebSocket attachments
 * (surviving DO hibernation with 0 SQLite writes) plus in-memory fallback maps
 * for socketless HTTP callers — never written to `notify_kv`.
 *
 * What must stay true:
 * - WS `presence` piggyback, WS `notify` (`path: "activity"`), and HTTP
 *   `POST /notifications/activity` produce identical normalized activity and
 *   target state while writing 0 `activity` / `target:*` rows to `notify_kv`.
 * - WS-reported activity survives DO hibernation via `ws.serializeAttachment`
 *   so desktop 45s lease deferral (`deferDue`) and iOS foreground suppression
 *   keep working across instance reconstruction with 0 SQLite writes.
 * - Immediate iOS read retirement still removes pending `notify_events` and
 *   clears `notify_unread` / bumps badge as before.
 * - A malformed piggyback never takes down the socket and still relays presence.
 * - Out-of-order/duplicate refreshes never replay reads or overwrite newer leases.
 * - Existing DOs with legacy `notify_kv` `activity` / `target:*` rows never
 *   crash and never get new `activity` / `target:*` rows written.
 */
import { env, runInDurableObject } from "cloudflare:test";
import { expect, it, vi } from "vitest";
import { RegistryRoom } from "../../src/registry/registry-room";
import { Notifications } from "../../src/notifications/notifications";
import { ACTIVITY_LEASE_MS, type Activity } from "../../src/notifications/notifications-model";
import { AUTH_USER_HEADER, type Env } from "../../src/env";
import { APNS_TEST_ENV, peer, recordingPushEnv } from "./support";

const ENV = { ...APNS_TEST_ENV, PUSH_DEVICES: {} as DurableObjectNamespace } as unknown as Env;

const activity = (over: Record<string, unknown> = {}) => ({
  clientId: "desktop-1", sequence: 1, platform: "desktop",
  foreground: true, interactionAgeMs: 0, chatId: "chat-a", ...over
});

const notificationsOf = (room: RegistryRoom): Notifications =>
  (room as unknown as { notifications: Notifications }).notifications;

const readLegacyKvActivity = (state: DurableObjectState) =>
  [...state.storage.sql.exec("SELECT key, value FROM notify_kv WHERE key = 'activity' OR key LIKE 'target:%'")];

const withSockets = (state: DurableObjectState, sockets: WebSocket[]): DurableObjectState =>
  new Proxy(state, {
    get(target, key) {
      if (key === "getWebSockets") return () => sockets;
      const value = Reflect.get(target, key, target);
      return typeof value === "function" ? value.bind(target) : value;
    }
  }) as DurableObjectState;

it("a presence frame carrying activity matches the HTTP report and writes 0 notify_kv lease rows", async () => {
  const viaFrame = await runInDurableObject(
    env.TEST_LOG.get(env.TEST_LOG.idFromName("act-presence-frame")),
    async (_, state) => {
      const p = peer("device-1");
      const room = new RegistryRoom(withSockets(state, [p.ws]), ENV);
      await room.webSocketMessage(p.ws, JSON.stringify({
        t: "presence", at: Date.now(), activity: activity()
      }));
      const attached = (p.ws.deserializeAttachment() as { activity?: Activity }).activity;
      return {
        list: notificationsOf(room).currentActivities(),
        target: notificationsOf(room).currentTarget("chat-a"),
        attached,
        kvRows: readLegacyKvActivity(state)
      };
    });

  const viaHttp = await runInDurableObject(
    env.TEST_LOG.get(env.TEST_LOG.idFromName("act-presence-http")),
    async (_, state) => {
      const room = new RegistryRoom(state, ENV);
      const response = await room.fetch(new Request(
        "https://registry/notifications/activity",
        { method: "POST", headers: { [AUTH_USER_HEADER]: "u", "content-type": "application/json" },
          body: JSON.stringify(activity()) }));
      expect(response.status).toBe(200);
      return {
        list: notificationsOf(room).currentActivities(),
        target: notificationsOf(room).currentTarget("chat-a"),
        kvRows: readLegacyKvActivity(state)
      };
    });

  expect(viaFrame.kvRows).toEqual([]);
  expect(viaHttp.kvRows).toEqual([]);
  expect(viaFrame.attached).toBeDefined();
  expect(viaFrame.list).toHaveLength(1);
  expect(viaFrame.list[0]!.chatId).toBe("chat-a");
  expect(viaFrame.list[0]!.foreground).toBe(true);
  expect(viaFrame.list[0]!.platform).toBe("desktop");
  expect(viaFrame.target?.clientId).toBe("desktop-1");

  // Same normalized shape from both transports, ignoring the wall clock each recorded.
  const strip = (v: Activity) => ({ ...v, receivedAt: 0, interactionAt: 0, openedAt: 0 });
  expect(strip(viaFrame.list[0]!)).toEqual(strip(viaHttp.list[0]!));
  expect(strip(viaFrame.attached!)).toEqual(strip(viaFrame.list[0]!));
  expect(viaFrame.target?.platform).toBe(viaHttp.target?.platform);
});

it("the piggyback still relays presence, and costs no extra inbound message or SQLite write", async () => {
  await runInDurableObject(
    env.TEST_LOG.get(env.TEST_LOG.idFromName("act-presence-relay")),
    async (_, state) => {
      const a = peer("device-a"), b = peer("device-b");
      const room = new RegistryRoom(withSockets(state, [a.ws, b.ws]), ENV);
      // ONE frame carries both the beat and the refresh.
      await room.webSocketMessage(a.ws, JSON.stringify({
        t: "presence", at: 1234, activity: activity()
      }));
      const relayed = b.frames.map(f => JSON.parse(f)).filter(f => f.t === "presence");
      expect(relayed).toHaveLength(1);
      expect(relayed[0].device).toBe("device-a");
      expect(relayed[0].at).toBe(1234);
      // The relay must not leak the viewport's activity to other devices.
      expect(relayed[0].activity).toBeUndefined();
      expect(notificationsOf(room).currentActivities()).toHaveLength(1);
      expect(readLegacyKvActivity(state)).toEqual([]);
    });
});

it("a malformed piggyback leaves presence working and the socket open", async () => {
  await runInDurableObject(
    env.TEST_LOG.get(env.TEST_LOG.idFromName("act-presence-bad")),
    async (_, state) => {
      const p = peer("device-1");
      const room = new RegistryRoom(withSockets(state, [p.ws]), ENV);
      for (const bad of [
        { clientId: "x" },                                    // missing fields
        { ...activity(), sequence: -1 },                      // invalid sequence
        { ...activity(), platform: "toaster" },               // unknown platform
        { ...activity(), chatId: "../../escape" },            // invalid id
        { ...activity(), interactionAgeMs: 99_999_999_999 }   // out of range
      ]) {
        await room.webSocketMessage(p.ws, JSON.stringify({
          t: "presence", at: Date.now(), activity: bad
        }));
      }
      // Nothing stored and nothing thrown.
      expect(notificationsOf(room).currentActivities()).toHaveLength(0);
      // The room is still healthy: a well-formed refresh right after the bad
      // ones is accepted normally.
      await room.webSocketMessage(p.ws, JSON.stringify({
        t: "presence", at: Date.now(), activity: activity({ sequence: 9 })
      }));
      const list = notificationsOf(room).currentActivities();
      expect(list).toHaveLength(1);
      expect(list[0]!.sequence).toBe(9);
      expect(readLegacyKvActivity(state)).toEqual([]);
    });
});

it("an out-of-order refresh cannot replay a read or refresh a stale lease", async () => {
  await runInDurableObject(
    env.TEST_LOG.get(env.TEST_LOG.idFromName("act-presence-order")),
    async (_, state) => {
      const p = peer("device-1");
      const room = new RegistryRoom(withSockets(state, [p.ws]), ENV);
      const send = (a: Record<string, unknown>) => room.webSocketMessage(
        p.ws, JSON.stringify({ t: "presence", at: Date.now(), activity: a }));
      await send(activity({ sequence: 5, chatId: "chat-a" }));
      await send(activity({ sequence: 2, chatId: "chat-old" }));  // stale, must lose
      const list = notificationsOf(room).currentActivities();
      expect(list).toHaveLength(1);
      expect(list[0]!.chatId).toBe("chat-a");
      expect(list[0]!.sequence).toBe(5);
      expect(notificationsOf(room).currentTarget("chat-old")).toBeUndefined();
      expect(readLegacyKvActivity(state)).toEqual([]);
    });
});

it("W3-1: WS activity survives DO hibernation via attachment and preserves desktop 45s deferral + iOS read retirement", async () => {
  await runInDurableObject(
    env.TEST_LOG.get(env.TEST_LOG.idFromName("act-hibernation-defer")),
    async (_, state) => {
      const start = Date.now();
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      const sends: unknown[] = [];
      const desktop = peer("mac-1");
      const phone = peer("ios-1");
      const proxied = withSockets(state, [desktop.ws, phone.ws]);
      const pushConfig = recordingPushEnv(sends);
      const settleAlarms = async (room: RegistryRoom) => {
        await (room as unknown as { alarmScheduling: Promise<void> }).alarmScheduling;
      };
      let lastRoom: RegistryRoom | undefined;
      try {
        // First DO instance: seed rows + recipient, then report desktop activity via WS presence.
        const first = new RegistryRoom(proxied, pushConfig);
        lastRoom = first;
        await first.webSocketMessage(desktop.ws, JSON.stringify({
          t: "hello", cursor: null, device: "mac-1", caps: ["notify"]
        }));
        await first.webSocketMessage(phone.ws, JSON.stringify({
          t: "hello", cursor: null, device: "ios-1", caps: ["notify"]
        }));
        state.storage.sql.exec("INSERT INTO notify_kv(key,value) VALUES('recipients',?)",
          JSON.stringify([{ id: "b".repeat(64), lease: "lease-ios", installationId: "phone", epoch: 1 }]));
        const seedRes = await first.fetch(new Request("https://registry/push?device=host", {
          method: "POST",
          headers: { [AUTH_USER_HEADER]: "u", "content-type": "application/json" },
          body: JSON.stringify({
            batch: "seed-1",
            ops: [
              { kind: "spaces", id: "proj", op: "upsert", hlc: "1788998400000-000001-host", set: { id: "proj" } },
              { kind: "chats", id: "chat-h", op: "upsert", hlc: "1788998400000-000002-host", set: { id: "chat-h", deviceId: "host", spaceId: "proj" } }
            ]
          })
        }));
        expect(seedRes.status).toBe(200);

        // Desktop views chat-h via WS presence piggyback (0 notify_kv writes).
        await first.webSocketMessage(desktop.ws, JSON.stringify({
          t: "presence", at: start,
          activity: activity({ clientId: "mac-1", platform: "desktop", sequence: 1, chatId: "chat-h" })
        }));
        expect(readLegacyKvActivity(state)).toEqual([]);

        // Queue a session completion event.
        await first.webSocketMessage(desktop.ws, JSON.stringify({
          t: "notify", id: "ev-1", path: "event",
          body: { chatId: "chat-h", deviceId: "host", status: "working", startedAt: start - 60_000, updatedAt: start }
        }));
        await first.webSocketMessage(desktop.ws, JSON.stringify({
          t: "notify", id: "ev-2", path: "event",
          body: { chatId: "chat-h", deviceId: "host", status: "idle", startedAt: start - 60_000, updatedAt: start + 1 }
        }));

        // Simulate DO hibernation: brand-new RegistryRoom over the same SQLite + live sockets.
        await settleAlarms(first);
        const second = new RegistryRoom(proxied, pushConfig);
        lastRoom = second;
        const notif = notificationsOf(second);
        expect(notif.currentTarget("chat-h")).toEqual({ clientId: "mac-1", platform: "desktop", at: start });

        // At +11s: desktop lease is still active -> defer past lease expiry (start + 45s + 1s).
        clock.mockReturnValue(start + 11_000);
        await notif.flush();
        expect(sends).toHaveLength(0);
        expect(notif.nextDue()).toBe(start + ACTIVITY_LEASE_MS + 1_000);

        // Refresh desktop activity via WS notify path: "activity" at +40s -> extends lease.
        clock.mockReturnValue(start + 40_000);
        await second.webSocketMessage(desktop.ws, JSON.stringify({
          t: "notify", id: "act-refresh", path: "activity",
          body: activity({ clientId: "mac-1", platform: "desktop", sequence: 2, chatId: "chat-h" })
        }));
        expect(readLegacyKvActivity(state)).toEqual([]);

        // Another hibernation cycle: lease extension survives in WS attachment.
        await settleAlarms(second);
        const third = new RegistryRoom(proxied, pushConfig);
        lastRoom = third;
        const notif3 = notificationsOf(third);
        clock.mockReturnValue(start + ACTIVITY_LEASE_MS + 1_000);
        await notif3.flush();
        expect(sends).toHaveLength(0);
        expect(notif3.nextDue()).toBe(start + 40_000 + ACTIVITY_LEASE_MS + 1_000);

        // Once desktop stops refreshing and lease expires -> falls back to iOS recipient.
        clock.mockReturnValue(start + 40_000 + ACTIVITY_LEASE_MS + 2_000);
        await notif3.flush();
        expect(sends).toHaveLength(1);

        // Queue another event and verify immediate iOS read retirement over WS notify.
        const t2 = start + 120_000;
        clock.mockReturnValue(t2);
        await third.webSocketMessage(desktop.ws, JSON.stringify({
          t: "notify", id: "ev-3", path: "event",
          body: { chatId: "chat-h", deviceId: "host", status: "working", startedAt: t2 - 60_000, updatedAt: t2 }
        }));
        await third.webSocketMessage(desktop.ws, JSON.stringify({
          t: "notify", id: "ev-4", path: "event",
          body: { chatId: "chat-h", deviceId: "host", status: "awaitingInput", startedAt: t2 - 60_000, updatedAt: t2 + 1 }
        }));
        expect([...state.storage.sql.exec("SELECT id FROM notify_events")]).toHaveLength(1);

        const beforeIdx = phone.frames.length;
        await third.webSocketMessage(phone.ws, JSON.stringify({
          t: "notify", id: "ios-read", path: "activity",
          body: activity({ clientId: "phone", platform: "ios", sequence: 1, chatId: "chat-h" })
        }));
        const reply = JSON.parse(phone.frames[beforeIdx]!) as { body: { readEventIds: string[]; badgeCount: number } };
        expect(reply.body.readEventIds).toHaveLength(1);
        expect(reply.body.badgeCount).toBe(0);
        expect([...state.storage.sql.exec("SELECT id FROM notify_events")]).toEqual([]);
        expect(readLegacyKvActivity(state)).toEqual([]);
      } finally {
        if (lastRoom) await settleAlarms(lastRoom);
        clock.mockRestore();
        await state.storage.deleteAlarm();
      }
    });
});

it("W3-1: coexists cleanly with legacy notify_kv rows without crashing or writing new ones", async () => {
  await runInDurableObject(
    env.TEST_LOG.get(env.TEST_LOG.idFromName("act-legacy-compat")),
    async (_, state) => {
      const start = Date.now();
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      try {
        const room = new RegistryRoom(state, ENV);
        // Simulate pre-Wave-3 DO rows sitting in notify_kv.
        state.storage.sql.exec(
          "INSERT INTO notify_kv(key,value) VALUES('activity', ?), ('target:chat-legacy', ?)",
          JSON.stringify([{ clientId: "old", platform: "desktop", foreground: true, interactionAt: start - 10_000, receivedAt: start - 10_000, openedAt: start - 10_000, chatId: "chat-legacy", sequence: 1 }]),
          JSON.stringify({ clientId: "old", platform: "desktop", at: start - 10_000 })
        );
        const notif = notificationsOf(room);
        // Reads legacy target without crashing.
        expect(notif.currentTarget("chat-legacy")).toEqual({
          clientId: "old", platform: "desktop", at: start - 10_000
        });
        // New activity overrides it in memory without updating notify_kv.
        notif.applyActivity(activity({ clientId: "phone", platform: "ios", sequence: 1, chatId: "chat-legacy" }));
        expect(notif.currentTarget("chat-legacy")).toEqual({
          clientId: "phone", platform: "ios", at: start
        });
        const storedTarget = [...state.storage.sql.exec("SELECT value FROM notify_kv WHERE key='target:chat-legacy'")][0];
        expect(JSON.parse(storedTarget!.value as string).clientId).toBe("old");
      } finally {
        clock.mockRestore();
      }
    });
});
