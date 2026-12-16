import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it, vi } from "vitest";
import { Notifications } from "../../src/notifications/notifications";
import { PushDevice } from "../../src/notifications/push-device";
import { ACTIVITY_LEASE_MS, defaultNotificationSettings } from "../../src/notifications/notifications-model";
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
