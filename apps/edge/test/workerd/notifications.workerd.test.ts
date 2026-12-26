import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it, vi } from "vitest";
import { Notifications } from "../../src/notifications/notifications";
import { PushDevice } from "../../src/notifications/push-device";
import {
  ACTIVITY_LEASE_MS,
  NOTIFICATION_EVENT_KINDS,
  defaultNotificationSettings,
  formatApnsAlert,
  type NoticeKind,
  type NotificationEventKind,
  type NotificationSourceKind
} from "../../src/notifications/notifications-model";
import type { PushMessage } from "../../src/notifications/apns";
import type { Row } from "../../src/registry/registry-core";
import { AUTH_USER_HEADER, type Env } from "../../src/env";
import { RegistryRoom } from "../../src/registry/registry-room";
import { APNS_TEST_ENV, recordingPushEnv, row, seedRecipient } from "./support";


describe("notification outbox on real Durable Object SQLite", () => {
  it("falls back from an expired desktop session target to iOS recipients", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("notifications-desktop-fallback"));
    await runInDurableObject(stub, async (_, state) => {
      const start = Date.now(), sends: unknown[] = [];
      const rows = new Map<string, Row>([
        ["chats/chat", row("chats", "chat", { deviceId: "host", spaceId: "project" })],
        ["spaces/project", row("spaces", "project", {})]
      ]);
      const service = new Notifications(state, recordingPushEnv(sends), (kind, id) => rows.get(`${kind}/${id}`), () => {});
      seedRecipient(state.storage.sql, start, "desktop", "desktop");
      const running = row("sessions", "chat", { chatId: "chat", deviceId: "host", status: "working",
        startedAt: start - 60_000, updatedAt: start });
      const done = row("sessions", "chat", { ...running.fields, status: "idle" });
      rows.set("sessions/chat", done);
      service.observe([{ before: running, after: done }], "host");
      const clock = vi.spyOn(Date, "now").mockReturnValue(start + 11_000);
      try {
        await service.flush(); expect(sends).toHaveLength(0);
        // N3: desktop lease cannot expire before target.at + ACTIVITY_LEASE_MS,
        // so the notice reschedules past lease expiry rather than waking in 15s.
        expect(service.nextDue()).toBe(start + ACTIVITY_LEASE_MS + 1_000);
        clock.mockReturnValue(start + 60_000);
        await service.flush(); expect(sends).toHaveLength(1);
      } finally { clock.mockRestore(); }
    });
  });
  it("N3: defers past desktop lease expiry without 15s alarm storms and sends immediately once expired", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("notifications-n3-desktop-lease"));
    await runInDurableObject(stub, async (_, state) => {
      const start = Date.now(), sends: unknown[] = [];
      const rows = new Map<string, Row>([
        ["chats/chat", row("chats", "chat", { deviceId: "host", spaceId: "project" })],
        ["spaces/project", row("spaces", "project", {})]
      ]);
      const service = new Notifications(state, recordingPushEnv(sends), (kind, id) => rows.get(`${kind}/${id}`), () => {});
      seedRecipient(state.storage.sql, start, "desktop", "desktop");
      const running = row("sessions", "chat", { chatId: "chat", deviceId: "host", status: "working",
        startedAt: start - 60_000, updatedAt: start });
      const asking = row("sessions", "chat", { ...running.fields, status: "awaitingInput" });
      rows.set("sessions/chat", asking);
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      try {
        service.observe([{ before: running, after: asking }], "host");
        // First flush at +11s: desktop target.at=start, lease expires at start+45s.
        // BadgeJob flushes at +11s and clears; remaining nextDue is the notice.
        clock.mockReturnValue(start + 11_000);
        await service.flush();
        expect(sends).toHaveLength(0);
        expect(service.nextDue()).toBe(start + ACTIVITY_LEASE_MS + 1_000);

        // Desktop refreshes its activity at +40s, right before the wakeup.
        clock.mockReturnValue(start + 40_000);
        service.applyActivity({
          clientId: "desktop", platform: "desktop", foreground: true,
          sequence: 1, interactionAgeMs: 0, chatId: "chat"
        });
        // Wakeup fires at start + 46s: desktop lease now expires at start + 85s.
        clock.mockReturnValue(start + ACTIVITY_LEASE_MS + 1_000);
        await service.flush();
        expect(sends).toHaveLength(0);
        expect(service.nextDue()).toBe(start + 40_000 + ACTIVITY_LEASE_MS + 1_000);

        // When target.at is near expiry (now + 15s > target.at + lease + 1s),
        // defer falls back to now + 15s.
        clock.mockReturnValue(start + 40_000 + ACTIVITY_LEASE_MS - 5_000);
        // Force a check while still within lease (e.g., overdue alarm at +80s).
        state.storage.sql.exec("UPDATE notify_events SET due = ?", start + 40_000 + ACTIVITY_LEASE_MS - 5_000);
        await service.flush();
        expect(sends).toHaveLength(0);
        expect(service.nextDue()).toBe(start + 40_000 + ACTIVITY_LEASE_MS - 5_000 + 15_000);

        // Once the desktop stops refreshing and the scheduled time arrives, send immediately.
        clock.mockReturnValue(service.nextDue()!);
        await service.flush();
        expect(sends).toHaveLength(1);
        expect(service.nextDue()).toBeUndefined();
      } finally { clock.mockRestore(); }
    });
  });
  it("PD2: short-circuits idempotent /register with zero PushDevice calls and returns inline badge", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("notifications-pd2-register"));
    await runInDurableObject(stub, async (_, state) => {
      const start = Date.now();
      const rows = new Map<string, Row>([
        ["chats/chat", row("chats", "chat", { deviceId: "host", spaceId: "project" })],
        ["spaces/project", row("spaces", "project", {})]
      ]);
      let deviceRegisterCalls = 0;
      let scheduleCalls = 0;
      let leaseNum = 0;
      const pushDevices = {
        idFromName: (name: string) => ({ toString: () => `do:${name}` }),
        idFromString: (id: string) => ({ toString: () => id }),
        get: () => ({
          fetch: async (req: Request) => {
            if (new URL(req.url).pathname === "/register") {
              deviceRegisterCalls += 1;
              leaseNum += 1;
              return Response.json({ lease: `lease-${leaseNum}` });
            }
            return Response.json({ sent: true });
          }
        })
      };
      const config = { ...APNS_TEST_ENV, PUSH_DEVICES: pushDevices } as unknown as Env;
      const service = new Notifications(state, config, (kind, id) => rows.get(`${kind}/${id}`), () => {
        scheduleCalls += 1;
      });
      const post = (path: string, body: unknown) =>
        service.fetch(new Request("https://test", { method: "POST", body: JSON.stringify(body) }), path);
      const token = "a".repeat(64);
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      try {
        // 1. Genuine first registration: hits PushDevice, queues badge, returns inline badge.
        const firstRes = await post("register", {
          installationId: "phone", epoch: 1, token, environment: "production"
        });
        expect(firstRes.status).toBe(200);
        const first = await firstRes.json() as Record<string, unknown>;
        expect(first).toEqual({
          scope: state.id.toString(),
          bindingId: `do:apns/production/${token}`,
          lease: "lease-1",
          badgeCount: 0,
          badgeRevision: 0
        });
        expect(deviceRegisterCalls).toBe(1);
        expect(scheduleCalls).toBe(1);
        expect(service.nextDue()).toBeDefined();

        // Flush the initial badge job so nothing is pending.
        await service.flush();
        expect(service.nextDue()).toBeUndefined();

        // Add an unread conversation so badgeCount/badgeRevision are non-zero.
        await post("event", { chatId: "chat", deviceId: "host", status: "working", startedAt: start - 60_000, updatedAt: start });
        await post("event", { chatId: "chat", deviceId: "host", status: "awaitingInput", startedAt: start - 60_000, updatedAt: start + 1 });
        clock.mockReturnValue(start + 12_000);
        await service.flush();
        expect(service.nextDue()).toBeUndefined();

        const scheduleBeforeIdempotent = scheduleCalls;
        // 2. Idempotent re-registration: ZERO PushDevice calls, ZERO schedule/badgeJob, inline badge returned.
        const againRes = await post("register", {
          installationId: "phone", epoch: 1, token, environment: "production"
        });
        expect(againRes.status).toBe(200);
        const again = await againRes.json() as Record<string, unknown>;
        expect(again).toEqual({
          scope: state.id.toString(),
          bindingId: `do:apns/production/${token}`,
          lease: "lease-1",
          badgeCount: 1,
          badgeRevision: 1
        });
        expect(deviceRegisterCalls).toBe(1);
        expect(scheduleCalls).toBe(scheduleBeforeIdempotent);
        expect(service.nextDue()).toBeUndefined();

        // 3. Genuine epoch bump: hits PushDevice, schedules badge, returns inline badge.
        const nextRes = await post("register", {
          installationId: "phone", epoch: 2, token, environment: "production"
        });
        expect(nextRes.status).toBe(200);
        expect(await nextRes.json()).toEqual({
          scope: state.id.toString(),
          bindingId: `do:apns/production/${token}`,
          lease: "lease-2",
          badgeCount: 1,
          badgeRevision: 1
        });
        expect(deviceRegisterCalls).toBe(2);
        expect(scheduleCalls).toBe(scheduleBeforeIdempotent + 1);
        expect(service.nextDue()).toBeDefined();

        // 4. Stale epoch rejected without calling PushDevice.
        const staleRes = await post("register", {
          installationId: "phone", epoch: 1, token, environment: "production"
        });
        expect(staleRes.status).toBe(409);
        expect(deviceRegisterCalls).toBe(2);

        // 5. Different token at same epoch does NOT short-circuit.
        const token2 = "b".repeat(64);
        const rotatedRes = await post("register", {
          installationId: "phone", epoch: 2, token: token2, environment: "production"
        });
        expect(rotatedRes.status).toBe(200);
        expect(await rotatedRes.json()).toMatchObject({
          bindingId: `do:apns/production/${token2}`,
          lease: "lease-3",
          badgeCount: 1,
          badgeRevision: 1
        });
        expect(deviceRegisterCalls).toBe(3);
      } finally { clock.mockRestore(); }
    });
  });
  it.each(["done", "error"] as const)("aggregates async children (%s) without announcing the parent's launch acknowledgement", async status => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName(`notifications-async-${status}`));
    await runInDurableObject(stub, async (_, state) => {
      const start = Date.now(), sent: { message: { kind: string } }[] = [];
      const rows = new Map<string, Row>([
        ["chats/chat", row("chats", "chat", { deviceId: "host", spaceId: "project" })],
        ["spaces/project", row("spaces", "project", {})]
      ]);
      const service = new Notifications(state, recordingPushEnv(sent), (kind, id) => rows.get(`${kind}/${id}`), () => {});
      seedRecipient(state.storage.sql, start);
      const running = row("sessions", "chat", { chatId: "chat", deviceId: "host", status: "working",
        startedAt: start - 60_000, updatedAt: start, subagents: [{ mode: "async", status: "running", updatedAt: start }] });
      const launched = row("sessions", "chat", { ...running.fields, status: "idle" });
      service.observe([{ before: undefined, after: running }], "host");
      service.observe([{ before: running, after: launched }], "host");
      expect(service.nextDue()).toBeUndefined();
      const finishedAt = start + 3 * 3_600_000;
      const finished = row("sessions", "chat", { ...launched.fields,
        subagents: [{ mode: "async", status, updatedAt: finishedAt }] });
      const clock = vi.spyOn(Date, "now").mockReturnValue(finishedAt);
      try {
        rows.set("sessions/chat", finished);
        service.observe([{ before: launched, after: finished }], "host");
        await service.flush(); expect(sent).toHaveLength(0);
        clock.mockReturnValue(finishedAt + 11_000);
        await service.flush();
        expect(sent).toHaveLength(1);
        expect(sent[0]?.message.kind).toBe(status === "done" ? "completed" : "failed");
      } finally { clock.mockRestore(); }
    });
  });
  it("notification requests cannot keep postponing a legacy dirty registry backup", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("notifications-backup-migration"));
    await runInDurableObject(stub, async (_, state) => {
      let backups = 0;
      const room = new RegistryRoom(state, { BLOBS: { put: async () => { backups++; } } } as unknown as Env);
      state.storage.sql.exec("INSERT INTO meta(key,value) VALUES('backupDirty','1'),('seq','1')");
      const request = () => room.fetch(new Request("https://registry/notifications/settings",
        { method: "PUT", headers: { [AUTH_USER_HEADER]: "user" }, body: JSON.stringify(defaultNotificationSettings()) }));
      const settled = () => (room as unknown as { alarmScheduling: Promise<void> }).alarmScheduling;
      const clock = vi.spyOn(Date, "now").mockReturnValue(Date.now());
      try {
        expect((await request()).status).toBe(200); await settled();
        const deadline = [...state.storage.sql.exec("SELECT value FROM meta WHERE key='backupDue'")][0]?.value;
        expect(Number(deadline)).toBeGreaterThan(0);
        clock.mockReturnValue(Date.now() + 5000);
        await request(); await settled();
        expect([...state.storage.sql.exec("SELECT value FROM meta WHERE key='backupDue'")][0]?.value).toBe(deadline);
        await room.alarm();
        expect(backups).toBe(1);
        expect(await state.storage.getAlarm()).toBeNull();
      } finally { clock.mockRestore(); await state.storage.deleteAlarm(); }
    });
  });
  it("persists the delay across reconstruction without backfilling an already sent event", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("notifications-suppression"));
    await runInDurableObject(stub, async (_, state) => {
      const start = Date.now(), sends: unknown[] = [];
      const rows = new Map<string, Row>();
      rows.set("chats/chat", row("chats", "chat", { deviceId: "host", spaceId: "project" }));
      rows.set("spaces/project", row("spaces", "project", { deviceId: "host" }));
      const config = recordingPushEnv(sends);
      const make = () => new Notifications(state, config, (kind, id) => rows.get(`${kind}/${id}`), () => {});
      let service = make();
      seedRecipient(state.storage.sql, start);
      const running = row("sessions", "chat", { chatId: "chat", deviceId: "host", status: "working", startedAt: start - 60_000, updatedAt: start });
      service.observe([{ before: undefined, after: running }], "host");
      const done = row("sessions", "chat", { ...running.fields, status: "idle" });
      rows.set("sessions/chat", done);
      service.observe([{ before: running, after: done }], "host");
      expect(service.nextDue()).toBeGreaterThan(start);
      service = make(); // same SQL storage, new instance (hibernation/restart)
      await service.flush();
      expect(sends).toHaveLength(0);
      await service.fetch(new Request("https://test", { method: "POST", body: JSON.stringify({
        clientId: "desktop", sequence: 1, platform: "desktop", foreground: true, interactionAgeMs: 0, chatId: null
      }) }), "activity");
      const clock = vi.spyOn(Date, "now").mockReturnValue(start + 11_000);
      try {
        await service.flush();
        expect(sends).toHaveLength(1);
        expect(service.nextDue()).toBeUndefined();
        clock.mockReturnValue(start + 300_000);
        await service.flush();
        expect(sends).toHaveLength(1);
      } finally { clock.mockRestore(); }
    });
  });

  it("delivers the selected session target once and cancels resolved questions", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("notifications-input"));
    await runInDurableObject(stub, async (_, state) => {
      const start = Date.now(), sends: unknown[] = [];
      const rows = new Map<string, Row>([
        ["chats/chat", row("chats", "chat", { deviceId: "host", spaceId: "project" })],
        ["spaces/project", row("spaces", "project", {})]
      ]);
      const config = recordingPushEnv(sends);
      const service = new Notifications(state, config, (kind, id) => rows.get(`${kind}/${id}`), () => {});
      seedRecipient(state.storage.sql, start);
      const running = row("sessions", "chat", { chatId: "chat", deviceId: "host", status: "working", startedAt: start - 60_000, updatedAt: start });
      const input = row("sessions", "chat", { ...running.fields, status: "awaitingInput" });
      service.observe([{ before: undefined, after: running }], "host");
      rows.set("sessions/chat", input);
      service.observe([{ before: running, after: input }], "host");
      await service.fetch(new Request("https://test", { method: "POST", body: JSON.stringify({
        clientId: "desktop", sequence: 1, platform: "desktop", foreground: true, interactionAgeMs: 0, chatId: null
      }) }), "activity");
      const clock = vi.spyOn(Date, "now").mockReturnValue(start + 11_000);
      try {
        await service.flush(); expect(sends).toHaveLength(1);
        expect(service.nextDue()).toBeUndefined();
        clock.mockReturnValue(start + 50_000);
        await service.flush(); expect(sends).toHaveLength(1);
        await service.flush(); expect(sends).toHaveLength(1);
        service.observe([{ before: running, after: input }], "host");
        rows.set("sessions/chat", running);
        clock.mockReturnValue(start + 65_000);
        await service.flush();
        expect(sends).toHaveLength(1);
      } finally { clock.mockRestore(); }
    });
  });

  it("announces every question of one turn once, whichever path reports it", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("notifications-repeat-input"));
    await runInDurableObject(stub, async (_, state) => {
      const start = Date.now(), sends: unknown[] = [];
      const rows = new Map<string, Row>([
        ["chats/chat", row("chats", "chat", { deviceId: "host", spaceId: "project" })],
        ["spaces/project", row("spaces", "project", {})]
      ]);
      const service = new Notifications(state, recordingPushEnv(sends), (kind, id) => rows.get(`${kind}/${id}`), () => {});
      seedRecipient(state.storage.sql, start);
      // The host keeps `startedAt` across awaitingInput → working: one run.
      const session = (status: string, at: number) =>
        row("sessions", "chat", { chatId: "chat", deviceId: "host", status, startedAt: start, updatedAt: at });
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      const event = async (status: string, at: number) => {
        clock.mockReturnValue(at);
        const response = await service.fetch(new Request("https://test", { method: "POST", body: JSON.stringify({
          chatId: "chat", deviceId: "host", status, startedAt: start, updatedAt: at }) }), "event");
        return response.json();
      };
      const mirror = (from: string, to: string, at: number, sentAt = at) => {
        clock.mockReturnValue(sentAt);
        service.observe([{ before: session(from, at - 1), after: session(to, at) }], "host");
      };
      const flush = async (at: number) => { clock.mockReturnValue(at); await service.flush(); };
      try {
        await event("working", start);
        expect(await event("awaitingInput", start + 1_000)).toMatchObject({ queued: true });
        mirror("working", "awaitingInput", start + 1_000);
        await flush(start + 12_000); expect(sends).toHaveLength(1);

        await event("working", start + 20_000);
        // The first question's mirror lands late, after it was answered.
        mirror("working", "awaitingInput", start + 1_000, start + 21_000);
        expect(await event("awaitingInput", start + 30_000)).toMatchObject({ queued: true });
        mirror("awaitingInput", "working", start + 20_000, start + 31_000);
        mirror("working", "awaitingInput", start + 30_000, start + 32_000);
        await flush(start + 42_000); expect(sends).toHaveLength(2);

        // A third question reported only by the registry mirror.
        mirror("awaitingInput", "working", start + 50_000);
        rows.set("sessions/chat", session("awaitingInput", start + 60_000));
        mirror("working", "awaitingInput", start + 60_000);
        await flush(start + 72_000); expect(sends).toHaveLength(3);
        await flush(start + 90_000); expect(sends).toHaveLength(3);
      } finally { clock.mockRestore(); }
    });
  });

  it("ignores baseline snapshots, non-host replication and short runs", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("notifications-baseline"));
    await runInDurableObject(stub, async (_, state) => {
      const now = Date.now();
      const rows = new Map<string, Row>([
        ["chats/chat", row("chats", "chat", { deviceId: "host", spaceId: "project" })],
        ["spaces/project", row("spaces", "project", {})]
      ]);
      const service = new Notifications(state, { ...APNS_TEST_ENV, PUSH_DEVICES: {} } as unknown as Env,
        (kind, id) => rows.get(`${kind}/${id}`), () => {});
      seedRecipient(state.storage.sql, now);
      const a = row("sessions", "chat", { deviceId: "host", chatId: "chat", status: "working", startedAt: now - 1000, updatedAt: now });
      const b = row("sessions", "chat", { ...a.fields, status: "idle" });
      service.observe([{ before: undefined, after: b }], "host");
      service.observe([{ before: a, after: b }], "phone");
      service.observe([{ before: a, after: b }], "host");
      expect(service.nextDue()).toBeUndefined();
      const bad = await service.fetch(new Request("https://test", {
        method: "PUT", body: JSON.stringify({ ...defaultNotificationSettings(), mutedProjects: ["../bad"] })
      }), "settings");
      expect(bad.status).toBe(400);
      const event = await service.fetch(new Request("https://test", { method: "POST", body: JSON.stringify({
        chatId: "chat", deviceId: "host", status: "working", updatedAt: now
      }) }), "event");
      expect(event.status).toBe(200);
      const done = await service.fetch(new Request("https://test", { method: "POST", body: JSON.stringify({
        chatId: "chat", deviceId: "host", status: "idle", startedAt: now - 60_000, updatedAt: now + 1
      }) }), "event");
      expect(done.status).toBe(200);
      expect(service.nextDue()).toBeDefined();
    });
  });

  it("normalizes legacy settings omitting standingRoutines on both PUT and stored SQLite GET", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("notifications-settings-compat"));
    await runInDurableObject(stub, async (_, state) => {
      const rows = new Map<string, Row>();
      const service = new Notifications(state, recordingPushEnv([]), (kind, id) => rows.get(`${kind}/${id}`), () => {});
      // Pre-Phase-1 stored settings without standingRoutines.
      state.storage.sql.exec("INSERT INTO notify_kv(key,value) VALUES('settings',?)",
        JSON.stringify({ mode: "always", completed: true, failed: false, input: true, subagents: true, mutedProjects: ["p1"] }));
      const getRes = await service.fetch(new Request("https://test", { method: "GET" }), "settings");
      expect(getRes.status).toBe(200);
      expect((await getRes.json() as { settings: Record<string, unknown> }).settings).toEqual({
        mode: "always", completed: true, failed: false, input: true, subagents: true,
        standingRoutines: false, mutedProjects: ["p1"]
      });
      // Older iOS client PUT omitting standingRoutines.
      const putRes = await service.fetch(new Request("https://test", {
        method: "PUT",
        body: JSON.stringify({ completed: true, failed: true, input: true, subagents: false, mutedProjects: [] })
      }), "settings");
      expect(putRes.status).toBe(200);
      expect((await putRes.json() as { settings: Record<string, unknown> }).settings).toEqual(defaultNotificationSettings());
      // Explicit standingRoutines: true persists cleanly.
      const optIn = await service.fetch(new Request("https://test", {
        method: "PUT",
        body: JSON.stringify({ ...defaultNotificationSettings(), standingRoutines: true })
      }), "settings");
      expect(optIn.status).toBe(200);
      expect((await optIn.json() as { settings: { standingRoutines: boolean } }).settings.standingRoutines).toBe(true);
    });
  });

  it("produces all 22 Phase 1 eventKinds end-to-end with sanitized projectName and PushDevice acceptance", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("notifications-all-22-semantics"));
    await runInDurableObject(stub, async (_, state) => {
      let now = Date.now();
      const clock = vi.spyOn(Date, "now").mockImplementation(() => now);
      const rows = new Map<string, Row>();
      const put = (r: Row) => { rows.set(`${r.kind}/${r.id}`, r); return r; };
      put(row("spaces", "project", { name: "  cypher\tcore\u0007  ", deviceId: "host" }));
      put(row("chats", "sess", { deviceId: "host", spaceId: "project" }));
      put(row("chats", "sub", { deviceId: "host", spaceId: "project",
        child: { parentChatId: "sess", parentRunId: "r", agent: "scout" } }));
      put(row("bots", "ws", { id: "ws", chatId: "wschat", hostDeviceId: "host", name: "SecretBotName" }));
      put(row("chats", "wschat", { id: "wschat", deviceId: "host", bot: { botId: "ws", origin: "owner" } }));

      // Real PushDevice check for every emitted alert message.
      const pushDeviceStub = env.TEST_LOG.get(env.TEST_LOG.idFromName("notifications-all-22-push-device"));
      const delivered: (PushMessage & Record<string, unknown>)[] = [];
      const service = new Notifications(state, {
        ...APNS_TEST_ENV,
        PUSH_DEVICES: {
          idFromString: (id: string) => id,
          get: () => ({
            fetch: async (request: Request) => {
              const payload = await request.json() as { message: PushMessage & Record<string, unknown> };
              if (payload.message.kind !== "badge") delivered.push(payload.message);
              return Response.json({ sent: true });
            }
          })
        }
      } as unknown as Env, (kind, id) => rows.get(`${kind}/${id}`), () => {});

      state.storage.sql.exec("INSERT INTO notify_kv(key,value) VALUES('recipients',?)",
        JSON.stringify([{ id: "b".repeat(64), lease: "lease", installationId: "phone", epoch: 1 }]));
      for (const chatId of ["sess", "sub"]) {
        state.storage.sql.exec("INSERT INTO notify_kv(key,value) VALUES(?,?)", `target:${chatId}`,
          JSON.stringify({ clientId: "phone", platform: "ios", at: now }));
      }
      // Enable subagents and standingRoutines so all 22 eventKinds flow out.
      await service.fetch(new Request("https://test", {
        method: "PUT",
        body: JSON.stringify({ ...defaultNotificationSettings(), subagents: true, standingRoutines: true })
      }), "settings");

      const postEvent = async (chatId: string, status: string, asking?: Record<string, unknown> | null, startedAt = now - 60_000) => {
        now += 1_000;
        const res = await service.fetch(new Request("https://test", {
          method: "POST",
          body: JSON.stringify({ chatId, deviceId: "host", status, startedAt, updatedAt: now, ...(asking === undefined ? {} : { asking }) })
        }), "event");
        expect(res.status).toBe(200);
      };
      const flush = async () => { now += 12_000; await service.flush(); };
      const record = (kind: string, id: string, fields: Row["fields"]) => {
        const before = rows.get(`${kind}/${id}`);
        const after = put(row(kind, id, { ...(before?.fields ?? {}), ...fields }));
        service.observe([{ before, after }], "host");
      };

      try {
        // 1-7: permission_warning, permission_command, permission_access, permission_network, permission_tool, question, goal_blocked
        await postEvent("sess", "working", null);
        for (const [reqId, asking] of [
          ["p1", { requestId: "p1", permission: "escalate", tone: "warning" }],
          ["p2", { requestId: "p2", permission: "escalate", tone: "neutral" }],
          ["p3", { requestId: "p3", permission: "access" }],
          ["p4", { requestId: "p4", permission: "network" }],
          ["p5", { requestId: "p5", permission: "tool" }],
          ["q1", { requestId: "q1" }],
          ["goal:g1", { requestId: "goal:g1" }]
        ] as [string, Record<string, unknown>][]) {
          await postEvent("sess", "awaitingInput", asking);
          await flush();
          expect(delivered.at(-1)?.projectName, reqId).toBe("cypher core");
        }
        // 8-9: session_completed, session_failed
        await postEvent("sess", "working", null, now - 60_000);
        await postEvent("sess", "idle", null, now - 60_000);
        await flush();
        await postEvent("sess", "working", null, now - 60_000);
        await postEvent("sess", "errored", null, now - 60_000);
        await flush();

        // 10-11: subagent_completed, subagent_failed
        await postEvent("sub", "working", null, now - 60_000);
        await postEvent("sub", "idle", null, now - 60_000);
        await flush();
        await postEvent("sub", "working", null, now - 60_000);
        await postEvent("sub", "errored", null, now - 60_000);
        await flush();

        // 12-13: topic_replied, topic_failed
        await postEvent("wschat", "working", null, now - 60_000);
        await postEvent("wschat", "idle", null, now - 60_000);
        await flush();
        await postEvent("wschat", "working", null, now - 60_000);
        await postEvent("wschat", "errored", null, now - 60_000);
        await flush();

        // 14-17: plan_proposed, plan_completed, plan_failed, plan_stopped
        record("botWork", "w-done", { id: "w-done", botId: "ws", chatId: "wschat", state: "proposed", createdAt: now });
        await flush();
        record("botWork", "w-done", { decision: { approve: true, at: now }, state: "running" });
        record("botWork", "w-done", { state: "done", endedAt: now });
        await flush();

        put(row("botWork", "w-fail", { id: "w-fail", botId: "ws", chatId: "wschat", state: "running", createdAt: now }));
        record("botWork", "w-fail", { state: "failed", endedAt: now });
        await flush();

        put(row("botWork", "w-stop", { id: "w-stop", botId: "ws", chatId: "wschat", state: "running", createdAt: now }));
        record("botWork", "w-stop", { state: "stopped", endedAt: now });
        await flush();

        // 18-19: bot_approval, peer_review
        record("botApprovals", "a1", { id: "a1", botId: "ws", threadChatId: "wschat", state: "pending", createdAt: now });
        await flush();
        record("botApprovals", "a1", { decision: { approve: true, at: now } });

        record("botExchanges", "x1", { id: "x1", botId: "ws", connectionId: "c", direction: "incoming", state: "awaitingReview", askedAt: now });
        await flush();
        record("botExchanges", "x1", { review: { send: true, at: now } });

        // 20-22: reminder, routine_completed, routine_failed
        put(row("botRoutines", "r-once", { id: "r-once", botId: "ws", schedule: { kind: "once", at: "2026-12-27T09:00" } }));
        record("botRoutines", "r-once", { lastRun: { at: now - 500, endedAt: now, outcome: "done" } });
        await flush();

        put(row("botRoutines", "r-daily", { id: "r-daily", botId: "ws", schedule: { kind: "daily", time: "09:00" } }));
        record("botRoutines", "r-daily", { lastRun: { at: now - 500, endedAt: now, outcome: "done" } });
        await flush();
        record("botRoutines", "r-daily", { lastRun: { at: now + 100, endedAt: now + 200, outcome: "failed" } });
        await flush();

        const seenKinds = new Set(delivered.map(m => m.eventKind));
        for (const expected of NOTIFICATION_EVENT_KINDS) {
          expect(seenKinds.has(expected), `missing emitted eventKind ${expected}`).toBe(true);
        }

        // Verify PushDevice accepts every emitted message and APNs formatting succeeds without leaking SecretBotName.
        expect(JSON.stringify(delivered)).not.toContain("SecretBotName");
        await runInDurableObject(pushDeviceStub, async (_, pdState) => {
          const scope = state.id.toString();
          const device = new PushDevice(pdState, {
            APNS_SENDER: { fetch: async () => Response.json({ result: "sent" }) }
          } as unknown as Env);
          const reg = await (await device.fetch(new Request("https://test/register", {
            method: "POST",
            body: JSON.stringify({ scope, installationId: "phone", epoch: 1, token: "0".repeat(64), environment: "production" })
          }))).json() as { lease: string };
          for (const msg of delivered) {
            const res = await device.fetch(new Request("https://test/send", {
              method: "POST",
              body: JSON.stringify({ scope, lease: reg.lease, message: msg })
            }));
            expect(res.status, `PushDevice rejected ${String(msg.eventKind)}`).toBe(200);
            expect(await res.json()).toEqual({ sent: true });
            const alert = formatApnsAlert(
              msg.kind as NoticeKind,
              msg.eventKind as NotificationEventKind,
              msg.sourceKind as NotificationSourceKind,
              Boolean(msg.workspaceId),
              msg.projectName as string | undefined
            );
            expect(alert.title.length).toBeGreaterThan(0);
            expect(alert.body.length).toBeGreaterThan(0);
          }
        });
      } finally { clock.mockRestore(); }
    });
  });
});

describe("PushDevice Phase 1 alert field validation", () => {
  it("accepts routine itemKind and Phase 1 metadata while rejecting invalid or leaky fields", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("push-device-phase1-validation"));
    await runInDurableObject(stub, async (_, state) => {
      const scope = "a".repeat(64);
      const device = new PushDevice(state, {
        APNS_SENDER: { fetch: async () => Response.json({ result: "sent" }) }
      } as unknown as Env);
      const post = (path: string, body: unknown) => device.fetch(new Request(`https://test${path}`, {
        method: "POST", body: JSON.stringify(body)
      }));
      const reg = await (await post("/register", {
        scope, installationId: "phone", epoch: 1, token: "0".repeat(64), environment: "production"
      })).json() as { lease: string };
      const base = {
        scope, chatId: "wschat", projectId: "ws", kind: "completed", expires: Date.now() + 60_000
      };
      // Valid routine notice.
      expect((await post("/send", {
        scope, lease: reg.lease,
        message: {
          ...base, id: crypto.randomUUID(), workspaceId: "ws",
          eventKind: "reminder", sourceKind: "routine", itemKind: "routine", itemId: "r1"
        }
      })).status).toBe(200);
      // Valid project session notice with projectName.
      expect((await post("/send", {
        scope, lease: reg.lease,
        message: {
          ...base, id: crypto.randomUUID(), chatId: "c1", projectId: "p1",
          kind: "input", eventKind: "permission_warning", sourceKind: "session", projectName: "cypher"
        }
      })).status).toBe(200);
      // Reject malformed eventKind, sourceKind, itemKind, over-long projectName, and projectName on workspace.
      for (const bad of [
        { eventKind: "not_a_real_event" },
        { sourceKind: "unknown" },
        { itemKind: "bogus", itemId: "x" },
        { projectName: "a".repeat(65) },
        { projectName: "" },
        { workspaceId: "ws", projectName: "Leaked" }
      ]) {
        expect((await post("/send", {
          scope, lease: reg.lease,
          message: { ...base, id: crypto.randomUUID(), ...bad }
        })).status, JSON.stringify(bad)).toBe(400);
      }
    });
  });
});

describe("global APNs token ownership", () => {
  it("does not serialize the external send behind the DO input gate", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("notifications-send-gate"));
    await runInDurableObject(stub, async (_, state) => {
      const device = new PushDevice(state, { NOTIFICATIONS_ENABLED: "false" } as Env);
      const request = new Request("https://test/send", { method: "POST",
        body: JSON.stringify({ scope: "a".repeat(64), lease: "bad", message: {
          id: crypto.randomUUID(), scope: "a".repeat(64), chatId: "chat", projectId: "project",
          kind: "completed", expires: Date.now() + 60_000
        } }) });
      // The send route must be entered directly; a malformed/stale request
      // returns immediately rather than waiting behind a DO gate.
      const response = await device.fetch(request);
      expect(response.status).toBe(200);
    });
  });
  it("rejects stale registration and old-account logout without touching the current owner", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("notifications-token-owner"));
    await runInDurableObject(stub, async (_, state) => {
      const device = new PushDevice(state, {} as Env);
      const scopeA = "a".repeat(64), scopeB = "b".repeat(64);
      const call = (path: string, body: object) => device.fetch(new Request(`https://test${path}`, {
        method: "POST", body: JSON.stringify(body)
      }));
      const registration = { installationId: "phone", token: "0".repeat(64), environment: "production" };
      const first = await (await call("/register", { ...registration, scope: scopeA, epoch: 1 })).json() as { lease: string };
      const again = await (await call("/register", { ...registration, scope: scopeA, epoch: 1 })).json() as { lease: string };
      expect(again.lease).toBe(first.lease);
      const second = await (await call("/register", { ...registration, scope: scopeB, epoch: 3 })).json() as { lease: string };
      expect(first.lease).not.toBe(second.lease);
      expect((await call("/register", { ...registration, scope: scopeA, epoch: 1 })).status).toBe(409);
      await call("/unregister", { scope: scopeA, lease: first.lease, epoch: 2 });
      expect((await state.storage.get<{ scope: string; active: boolean }>("registration"))?.scope).toBe(scopeB);
      expect((await state.storage.get<{ active: boolean }>("registration"))?.active).toBe(true);
      await call("/unregister", { scope: scopeB, lease: second.lease, epoch: 4 });
      expect((await state.storage.get<{ token: string }>("registration"))?.token).toBe("");
      expect((await call("/register", { ...registration, scope: scopeB, epoch: 3 })).status).toBe(409);
      expect((await call("/register", { ...registration, scope: scopeB, epoch: 5 })).status).toBe(200);
      for (let index = 0; index < 66; index++) {
        expect((await call("/register", { ...registration, installationId: `fresh-${index}`,
          scope: scopeB, epoch: 1 })).status).toBe(200);
      }
      expect((await call("/register", { ...registration, scope: scopeA, epoch: 1000 })).status).toBe(409);
    });
  });
});
