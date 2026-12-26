import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it, vi } from "vitest";
import { Notifications } from "../../src/notifications/notifications";
import { PushDevice } from "../../src/notifications/push-device";
import { defaultNotificationSettings } from "../../src/notifications/notifications-model";
import type { BadgeSnapshot, PushMessage } from "../../src/notifications/apns";
import type { Env } from "../../src/env";
import type { Row } from "../../src/registry/registry-core";
import { pushEnv, row } from "./support";

function fixture(state: DurableObjectState) {
  const rows = new Map<string, Row>();
  for (const id of ["one", "two"]) rows.set(`chats/${id}`, row("chats", id, { spaceId: "project", deviceId: "host" }));
  rows.set("spaces/project", row("spaces", "project", {}));
  const calls: PushMessage[] = [];
  const sentTo: { lease: string; message: PushMessage }[] = [];
  let sendHook: ((message: PushMessage) => Promise<void>) | undefined;
  let sendResult: (message: PushMessage, lease: string) => { sent?: boolean; permanent?: boolean } = () => ({ sent: true });
  const config = pushEnv(async r => {
    const body = await r.json() as { lease: string; message: PushMessage };
    calls.push(body.message);
    sentTo.push({ lease: body.lease, message: body.message });
    await sendHook?.(body.message);
    return Response.json(sendResult(body.message, body.lease));
  });
  const make = () => new Notifications(state, config, (kind, id) => rows.get(`${kind}/${id}`), () => {});
  let service = make();
  state.storage.sql.exec("INSERT INTO notify_kv(key,value) VALUES('recipients',?)", JSON.stringify([
    { id: "a".repeat(64), installationId: "phone", lease: "lease-a", epoch: 1 },
    { id: "b".repeat(64), installationId: "phone2", lease: "lease-b", epoch: 1 }
  ]));
  for (const id of ["one", "two"]) state.storage.sql.exec("INSERT INTO notify_kv(key,value) VALUES(?,?)", `target:${id}`,
    JSON.stringify({ clientId: "phone", platform: "ios", at: Date.now() }));
  const request = async (path: string, method: string, body?: unknown) => {
    const response = await service.fetch(new Request("https://test", { method,
      ...(body === undefined ? {} : { body: JSON.stringify(body) }) }), path);
    expect(response.status).toBe(200);
    return response.json() as Promise<BadgeSnapshot & { readEventIds?: string[] }>;
  };
  return {
    rows, calls, sentTo, config, request,
    restart: () => { service = make(); },
    flush: () => service.flush(),
    nextDue: () => service.nextDue(),
    snapshot: () => request("settings", "GET"),
    settings: (body: unknown) => request("settings", "PUT", body),
    onSend: (hook: (message: PushMessage) => Promise<void>) => { sendHook = hook; },
    onSendResult: (hook: (message: PushMessage, lease: string) => { sent?: boolean; permanent?: boolean }) => { sendResult = hook; },
    /** Another device (the desktop) opened the chat: its synced seen marker
     * lands as a chat-row write through the registry, like any push. */
    seen: (chatId: string, at: number, lastMessageAt?: number) => {
      const before = rows.get(`chats/${chatId}`)!;
      const after = { ...before, fields: { ...before.fields, lastSeenAt: at,
        ...(lastMessageAt === undefined ? {} : { lastMessageAt }) } };
      rows.set(`chats/${chatId}`, after);
      service.observe([{ before, after }], "desktop");
    },
    observe: (changes: { before: Row | undefined; after: Row }[], device = "host") => {
      for (const { after } of changes) rows.set(`${after.kind}/${after.id}`, after);
      service.observe(changes, device);
    },
    view: (chatId: string | null, sequence: number, foreground = true) => request("activity", "POST",
      { clientId: "phone", platform: "ios", chatId, sequence, foreground, interactionAgeMs: 0 }),
    enqueue: async (chatId: string, status = "idle", duration = 60_000) => {
      const now = Date.now();
      await request("event", "POST", { chatId, deviceId: "host", status: "working", updatedAt: now - 1, startedAt: now - duration });
      await request("event", "POST", { chatId, deviceId: "host", status, updatedAt: now, startedAt: now - duration });
    }
  };
}

describe("durable unread-conversation badges", () => {
  it("counts chats once, survives alert delivery/restart, and clears only the opened chat", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("badges-unread"));
    await runInDurableObject(stub, async (_, state) => {
      const f = fixture(state), start = Date.now();
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      try {
        await f.enqueue("one");
        clock.mockReturnValue(start + 1_000);
        await f.enqueue("one", "errored");
        expect((await f.snapshot()).badgeCount).toBe(1);
        await f.enqueue("two", "awaitingInput");
        expect((await f.snapshot()).badgeCount).toBe(2);
        clock.mockReturnValue(start + 12_000);
        await f.flush();
        expect(f.calls.filter(m => m.kind !== "badge").map(m => m.badgeCount)).toEqual([2, 2]);
        // PD1: phone ("lease-a") already got the alerts at this badgeRevision,
        // so only phone2 ("lease-b") receives the badge-only push.
        expect(f.sentTo.filter(s => s.message.kind === "badge").map(s => [s.lease, s.message.badgeCount]))
          .toEqual([["lease-b", 2]]);
        f.restart();
        expect((await f.snapshot()).badgeCount).toBe(2);
        expect((await f.view(null, 1)).badgeCount).toBe(2); // Home does not read all
        const read = await f.view("one", 2);
        expect(read.badgeCount).toBe(1);
        expect(read.readEventIds).toHaveLength(1); // event has left the outbox
        await f.flush();
        expect(f.calls.slice(-2).map(m => [m.kind, m.badgeCount])).toEqual([["badge", 1], ["badge", 1]]);
        await f.view("two", 3);
        await f.flush();
        expect(f.calls.slice(-2).map(m => m.badgeCount)).toEqual([0, 0]);
        expect((await f.snapshot()).badgeCount).toBe(0);
        await f.view(null, 4);
        clock.mockReturnValue(start + 120_000);
        await f.enqueue("one");
        expect((await f.snapshot()).badgeCount).toBe(1);
      } finally { clock.mockRestore(); }
    });
  });

  it("clears every phone's badge when the session is opened on another device", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("badges-seen-elsewhere"));
    await runInDurableObject(stub, async (_, state) => {
      const f = fixture(state), start = Date.now();
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      try {
        await f.enqueue("one");
        await f.enqueue("two", "awaitingInput");
        expect((await f.snapshot()).badgeCount).toBe(2);
        // A marker older than the event (opened mid-run) reads nothing.
        f.seen("one", start - 10_000);
        expect((await f.snapshot()).badgeCount).toBe(2);
        // Opened on the desktop after it finished, still inside the alert
        // delay: the unread count drops and the phone alert is withdrawn.
        clock.mockReturnValue(start + 3_000);
        f.seen("one", start + 3_000);
        expect((await f.snapshot()).badgeCount).toBe(1);
        clock.mockReturnValue(start + 12_000);
        await f.flush();
        const alerts = f.calls.filter(m => m.kind !== "badge");
        expect(alerts.map(m => "chatId" in m ? m.chatId : undefined)).toEqual(["two"]);
        expect(f.sentTo.filter(s => s.message.kind === "badge").map(s => [s.lease, s.message.badgeCount]))
          .toEqual([["lease-b", 1]]);
        // After delivery too: the phones get a badge-only update to zero.
        f.seen("two", start + 12_000);
        await f.flush();
        expect(f.calls.slice(-2).map(m => [m.kind, m.badgeCount])).toEqual([["badge", 0], ["badge", 0]]);
        // An event arriving after the marker already covers it (the desktop
        // was watching as it finished) never counts or alerts.
        clock.mockReturnValue(start + 120_000);
        f.seen("one", start + 120_500);
        await f.enqueue("one");
        expect((await f.snapshot()).badgeCount).toBe(0);
        // A later run is new again.
        clock.mockReturnValue(start + 240_000);
        await f.enqueue("one");
        expect((await f.snapshot()).badgeCount).toBe(1);
      } finally { clock.mockRestore(); }
    });
  });

  it("retires unread rows whose seen marker moved before the Worker could observe it", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("badges-stale-seen"));
    await runInDurableObject(stub, async (_, state) => {
      const f = fixture(state), start = Date.now();
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      try {
        await f.enqueue("one");
        await f.enqueue("two");
        expect((await f.snapshot()).badgeCount).toBe(2);
        // Read on the desktop by a registry that never told Notifications
        // (the pre-seen-marker Worker): no later write will retire the row.
        const chat = f.rows.get("chats/one")!;
        chat.fields = { ...chat.fields, lastSeenAt: start + 5_000 };
        // A legacy row without eventAt falls back to the latest message.
        const legacy = state.storage.sql.exec("SELECT value FROM notify_unread WHERE chat_id='two'").one();
        const { eventAt: _, ...old } = JSON.parse(legacy.value as string);
        state.storage.sql.exec("UPDATE notify_unread SET value=? WHERE chat_id='two'", JSON.stringify(old));
        const two = f.rows.get("chats/two")!;
        two.fields = { ...two.fields, lastSeenAt: start - 1_000, lastMessageAt: start };
        expect((await f.snapshot()).badgeCount).toBe(1);
        two.fields = { ...two.fields, lastSeenAt: start };
        expect((await f.snapshot()).badgeCount).toBe(0);
      } finally { clock.mockRestore(); }
    });
  });

  it("reads a subagent's unread event through its parent session", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("badges-child"));
    await runInDurableObject(stub, async (_, state) => {
      const f = fixture(state), start = Date.now();
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      const child = (id: string) => f.rows.set(`chats/${id}`, { kind: "chats", id, seq: 1, deleted: false, clocks: {},
        fields: { spaceId: "project", deviceId: "host", child: { parentChatId: "one", parentRunId: "run", agent: "planner" } } });
      try {
        child("kid");
        child("kid2");
        await f.enqueue("kid", "awaitingInput");
        await f.enqueue("kid2", "awaitingInput");
        expect((await f.snapshot()).badgeCount).toBe(2);
        // A parent marker older than the event reads nothing.
        f.seen("one", start - 10_000);
        expect((await f.snapshot()).badgeCount).toBe(2);
        clock.mockReturnValue(start + 3_000);
        f.seen("one", start + 3_000);
        expect((await f.snapshot()).badgeCount).toBe(0);
        // Already covered by the parent's marker when the Worker looks again.
        clock.mockReturnValue(start + 120_000);
        await f.enqueue("kid", "awaitingInput");
        expect((await f.snapshot()).badgeCount).toBe(1);
        f.rows.get("chats/one")!.fields.lastSeenAt = start + 121_000;
        expect((await f.snapshot()).badgeCount).toBe(0);
      } finally { clock.mockRestore(); }
    });
  });

  it("excludes short/disabled/muted/archived events and prunes unread badges on preference changes", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("badges-filter"));
    await runInDurableObject(stub, async (_, state) => {
      const f = fixture(state), start = Date.now();
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      try {
        await f.enqueue("one", "idle", 1_000);
        expect((await f.snapshot()).badgeCount).toBe(0);
        clock.mockReturnValue(start + 1_000);
        await f.enqueue("one", "errored");
        expect((await f.snapshot()).badgeCount).toBe(1);
        expect((await f.settings({ ...defaultNotificationSettings(), failed: false })).badgeCount).toBe(0);
        clock.mockReturnValue(start + 2_000);
        await f.enqueue("two");
        expect((await f.snapshot()).badgeCount).toBe(1);
        f.rows.get("chats/two")!.fields.archived = true;
        expect((await f.snapshot()).badgeCount).toBe(0);
        f.rows.get("chats/two")!.fields.archived = false;
        await f.settings({ ...defaultNotificationSettings(), mutedProjects: ["project"] });
        clock.mockReturnValue(start + 3_000);
        await f.enqueue("two");
        expect((await f.snapshot()).badgeCount).toBe(0);
      } finally { clock.mockRestore(); }
    });
  });

  it("counts what the desktop's Dock badge counts: no hidden workspace threads, workspace sessions only while they ask", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("badges-workspace"));
    await runInDurableObject(stub, async (_, state) => {
      const f = fixture(state), start = Date.now();
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      const chat = (id: string, fields: Row["fields"]) =>
        f.rows.set(`chats/${id}`, row("chats", id, { spaceId: "project", deviceId: "host", ...fields }));
      try {
        // A peer's thread never asks the owner. (Routine and plan threads
        // ask through their workspace's Needs you: workspace-needs-you.)
        chat("routine", { bot: { botId: "ws", origin: "peer", thread: { kind: "peer", connectionId: "c" } } });
        chat("memory", { memory: { kind: "consolidate" } });
        chat("plan", { startedBy: { botId: "ws", workId: "w" } });
        chat("kid", { child: { parentChatId: "routine", parentRunId: "run", agent: "planner" } });
        for (const id of ["routine", "memory", "plan", "kid"]) state.storage.sql.exec(
          "INSERT INTO notify_kv(key,value) VALUES(?,?)", `target:${id}`,
          JSON.stringify({ clientId: "phone", platform: "ios", at: Date.now() }));
        for (const id of ["routine", "memory"]) {
          for (const status of ["idle", "errored", "awaitingInput"]) {
            const now = Date.now();
            const reply = await f.request("event", "POST",
              { chatId: id, deviceId: "host", status, updatedAt: now, startedAt: now - 60_000 });
            expect(reply).toEqual({ ok: true, ignored: true, reason: "hidden" });
            clock.mockReturnValue(Date.now() + 1_000);
          }
        }
        await f.enqueue("kid", "awaitingInput");
        await f.enqueue("plan");
        clock.mockReturnValue(Date.now() + 1_000);
        await f.enqueue("plan", "errored");
        expect((await f.snapshot()).badgeCount).toBe(0);
        // Its question is the owner's.
        clock.mockReturnValue(Date.now() + 1_000);
        await f.enqueue("plan", "awaitingInput");
        await f.enqueue("one");
        expect((await f.snapshot()).badgeCount).toBe(2);
        clock.mockReturnValue(Date.now() + 12_000);
        await f.flush();
        expect(f.calls.filter(m => m.kind !== "badge").map(m => "chatId" in m ? m.chatId : undefined).sort())
          .toEqual(["one", "plan"]);
        // Answered in the workspace (the session itself never opened): it
        // stops counting as soon as it works again, as on the desktop.
        clock.mockReturnValue(Date.now() + 1_000);
        await f.request("event", "POST", { chatId: "plan", deviceId: "host", status: "working",
          updatedAt: Date.now(), startedAt: Date.now() - 60_000 });
        expect((await f.snapshot()).badgeCount).toBe(1);
        // A row counted before its workspace stamped it leaves on the next look.
        chat("late", {});
        clock.mockReturnValue(Date.now() + 1_000);
        await f.enqueue("late");
        expect((await f.snapshot()).badgeCount).toBe(2);
        f.rows.get("chats/late")!.fields.startedBy = { botId: "ws" };
        expect((await f.snapshot()).badgeCount).toBe(1);
      } finally { clock.mockRestore(); }
    });
  });

  it("a read during badge delivery replaces the old job with an absolute zero", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("badges-race"));
    await runInDurableObject(stub, async (_, state) => {
      const f = fixture(state), start = Date.now();
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      try {
        await f.enqueue("one");
        f.onSend(async message => {
          if (message.kind === "badge" && message.badgeCount === 1) {
            await f.view("one", 1);
          }
        });
        clock.mockReturnValue(start + 11_000);
        await f.flush();
        await f.flush();
        expect((await f.snapshot()).badgeCount).toBe(0);
        expect(f.calls.slice(-2).map(m => [m.kind, m.badgeCount])).toEqual([["badge", 0], ["badge", 0]]);
        const count = f.calls.length;
        clock.mockReturnValue(start + 60_000);
        await f.flush();
        expect(f.calls).toHaveLength(count);
      } finally { clock.mockRestore(); }
    });
  });

  it("disabled delivery clears badge work instead of spinning an overdue alarm", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("badges-disabled"));
    await runInDurableObject(stub, async (_, state) => {
      const f = fixture(state);
      await f.enqueue("one");
      f.config.NOTIFICATIONS_ENABLED = "false";
      await f.flush();
      expect(state.storage.sql.exec("SELECT value FROM notify_kv WHERE key='badgeJob'").one().value).toBe("null");
      expect(f.calls).toHaveLength(0);
    });
  });

  it("alert expiry is not a read and does not erase the unread session", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("badges-expiry"));
    await runInDurableObject(stub, async (_, state) => {
      const f = fixture(state), start = Date.now();
      await f.enqueue("one");
      const clock = vi.spyOn(Date, "now").mockReturnValue(start + 601_000);
      try {
        await f.flush();
        expect(f.calls).toHaveLength(0);
        expect((await f.snapshot()).badgeCount).toBe(1);
        expect((await f.view("one", 1)).badgeCount).toBe(0);
      } finally { clock.mockRestore(); }
    });
  });

  it("PD1: skips badge-only push when all recipients got the alert at that revision and clears badgeJob", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("badges-pd1-all-covered"));
    await runInDurableObject(stub, async (_, state) => {
      const f = fixture(state), start = Date.now();
      // Single recipient: the alert covers every registration in the account.
      state.storage.sql.exec("UPDATE notify_kv SET value=? WHERE key='recipients'", JSON.stringify([
        { id: "a".repeat(64), installationId: "phone", lease: "lease-a", epoch: 1 }
      ]));
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      try {
        await f.enqueue("one");
        const snap = await f.snapshot();
        expect(snap).toMatchObject({ badgeCount: 1, badgeRevision: 1 });
        clock.mockReturnValue(start + 11_000);
        await f.flush();
        expect(f.sentTo.map(s => [s.lease, s.message.kind, s.message.badgeCount, s.message.badgeRevision]))
          .toEqual([["lease-a", "completed", 1, 1]]);
        expect(f.nextDue()).toBeUndefined();
        expect(state.storage.sql.exec("SELECT value FROM notify_kv WHERE key='badgeJob'").one().value).toBe("null");

        // A transient alert failure must NOT skip the badge push.
        clock.mockReturnValue(start + 120_000);
        await f.enqueue("two", "awaitingInput");
        f.onSendResult(m => m.kind === "input" ? { sent: false } : { sent: true });
        clock.mockReturnValue(start + 131_000);
        await f.flush();
        expect(f.sentTo.slice(-2).map(s => [s.lease, s.message.kind, s.message.badgeCount, s.message.badgeRevision]))
          .toEqual([["lease-a", "input", 2, 2], ["lease-a", "badge", 2, 2]]);
      } finally { clock.mockRestore(); }
    });
  });

  it("PD1: updating an already-unread chat does not bump badgeRevision or queue a badgeJob", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("badges-pd1-noop-unread"));
    await runInDurableObject(stub, async (_, state) => {
      const f = fixture(state), start = Date.now();
      state.storage.sql.exec("UPDATE notify_kv SET value=? WHERE key='recipients'", JSON.stringify([
        { id: "a".repeat(64), installationId: "phone", lease: "lease-a", epoch: 1 }
      ]));
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      try {
        await f.enqueue("one");
        const first = await f.snapshot();
        expect(first).toMatchObject({ badgeCount: 1, badgeRevision: 1 });
        clock.mockReturnValue(start + 11_000);
        await f.flush();
        expect(state.storage.sql.exec("SELECT value FROM notify_kv WHERE key='badgeJob'").one().value).toBe("null");

        // Second transition on the same already-unread chat keeps badgeCount=1:
        // badgeRevision must not bump and no new badgeJob may be queued.
        clock.mockReturnValue(start + 120_000);
        await f.enqueue("one", "errored");
        const second = await f.snapshot();
        expect(second).toMatchObject({ badgeCount: 1, badgeRevision: 1 });
        expect(state.storage.sql.exec("SELECT value FROM notify_kv WHERE key='badgeJob'").one().value).toBe("null");

        // Opening the chat still clears the updated unread row and bumps revision.
        const afterRead = await f.view("one", 1);
        expect(afterRead).toMatchObject({ badgeCount: 0, badgeRevision: 2 });
      } finally { clock.mockRestore(); }
    });
  });

  it("PD1: a read during alert delivery bumps badgeRevision so the alerted recipient still receives the new badge", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("badges-pd1-rev-bump-during-alert"));
    await runInDurableObject(stub, async (_, state) => {
      const f = fixture(state), start = Date.now();
      state.storage.sql.exec("UPDATE notify_kv SET value=? WHERE key='recipients'", JSON.stringify([
        { id: "a".repeat(64), installationId: "phone", lease: "lease-a", epoch: 1 }
      ]));
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      try {
        await f.enqueue("one");
        f.onSend(async message => {
          if (message.kind === "completed") {
            await f.view("one", 1);
          }
        });
        clock.mockReturnValue(start + 11_000);
        await f.flush();
        // Alert carried rev 1, read bumped to rev 2 during await -> flushBadge
        // must send badge (count=0, rev=2) to phone rather than skipping it.
        expect(f.sentTo.map(s => [s.lease, s.message.kind, s.message.badgeCount, s.message.badgeRevision]))
          .toEqual([
            ["lease-a", "completed", 1, 1],
            ["lease-a", "badge", 0, 2]
          ]);
      } finally { clock.mockRestore(); }
    });
  });

  it("tracks durable badges for finished plans, routines, reminders, and parallel open topics", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("badges-phase1-outcomes-and-topics"));
    await runInDurableObject(stub, async (_, state) => {
      const f = fixture(state), start = Date.now();
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      try {
        f.rows.set("bots/ws", row("bots", "ws", { id: "ws", chatId: "wschat", hostDeviceId: "host" }));
        f.rows.set("chats/wschat", row("chats", "wschat", { id: "wschat", deviceId: "host", bot: { botId: "ws", origin: "owner" } }));
        f.rows.set("botSegments/wschat", row("botSegments", "wschat", { id: "wschat", botId: "ws", chatId: "wschat", state: "open" }));
        f.rows.set("chats/topic-2", row("chats", "topic-2", { id: "topic-2", deviceId: "host", bot: { botId: "ws", origin: "owner" } }));
        f.rows.set("botSegments/topic-2", row("botSegments", "topic-2", { id: "topic-2", botId: "ws", chatId: "topic-2", state: "open" }));

        // 1. Finished plan on topic-2 + once reminder on wschat = 2 independent unread conversations.
        const workRunning = row("botWork", "w2", { id: "w2", botId: "ws", chatId: "topic-2", state: "running" });
        f.rows.set("botWork/w2", workRunning);
        f.observe([{ before: workRunning, after: row("botWork", "w2", { ...workRunning.fields, state: "done", endedAt: start }) }]);

        const remBefore = row("botRoutines", "r-rem", { id: "r-rem", botId: "ws", schedule: { kind: "once", at: "2026-12-27T09:00" } });
        f.rows.set("botRoutines/r-rem", remBefore);
        f.observe([{ before: remBefore, after: row("botRoutines", "r-rem", { ...remBefore.fields, lastRun: { at: start - 500, endedAt: start, outcome: "done" } }) }]);

        expect((await f.snapshot()).badgeCount).toBe(2);
        clock.mockReturnValue(start + 12_000);
        await f.flush();
        // Both survive flush (not dropped by itemPending).
        expect((await f.snapshot()).badgeCount).toBe(2);

        // Turning off completed & standingRoutines prunes plan_completed (topic-2), but keeps reminder (wschat)!
        await f.settings({ ...defaultNotificationSettings(), completed: false, standingRoutines: false });
        expect((await f.snapshot()).badgeCount).toBe(1);

        // Advancing botRoutines.lastSeenRunAt clears the reminder badge.
        const remDone = f.rows.get("botRoutines/r-rem")!;
        f.observe([{ before: remDone, after: row("botRoutines", "r-rem", { ...remDone.fields, lastSeenRunAt: start + 1_000 }) }], "phone");
        expect((await f.snapshot()).badgeCount).toBe(0);

        // Standing routine with opt-in enabled marks unread, then prunes when standingRoutines toggled off.
        await f.settings({ ...defaultNotificationSettings(), standingRoutines: true });
        const standBefore = row("botRoutines", "r-stand", { id: "r-stand", botId: "ws", schedule: { kind: "daily", time: "09:00" } });
        f.rows.set("botRoutines/r-stand", standBefore);
        clock.mockReturnValue(start + 20_000);
        f.observe([{ before: standBefore, after: row("botRoutines", "r-stand", { ...standBefore.fields, lastRun: { at: start + 19_000, endedAt: start + 20_000, outcome: "done" } }) }]);
        expect((await f.snapshot()).badgeCount).toBe(1);
        await f.settings({ ...defaultNotificationSettings(), standingRoutines: false });
        expect((await f.snapshot()).badgeCount).toBe(0);

        // Closing topic-2 prunes any unread badge still held on topic-2.
        await f.settings(defaultNotificationSettings());
        const w3Run = row("botWork", "w3", { id: "w3", botId: "ws", chatId: "topic-2", state: "running" });
        f.rows.set("botWork/w3", w3Run);
        clock.mockReturnValue(start + 30_000);
        f.observe([{ before: w3Run, after: row("botWork", "w3", { ...w3Run.fields, state: "done", endedAt: start + 30_000 }) }]);
        expect((await f.snapshot()).badgeCount).toBe(1);
        const seg2 = f.rows.get("botSegments/topic-2")!;
        f.observe([{ before: seg2, after: row("botSegments", "topic-2", { ...seg2.fields, state: "closed" }) }]);
        expect((await f.snapshot()).badgeCount).toBe(0);
      } finally { clock.mockRestore(); }
    });
  });
});

describe("badge token ownership and ordering", () => {
  it("normalizes old counts, deduplicates retries and isolates account switches", async () => {
    const stub = env.TEST_LOG.get(env.TEST_LOG.idFromName("badge-token-order"));
    await runInDurableObject(stub, async (_, state) => {
      const calls: PushMessage[] = [];
      const device = new PushDevice(state, { APNS_SENDER: { fetch: async (r: Request) => {
        calls.push((await r.json() as { message: PushMessage }).message);
        return Response.json({ result: "sent" });
      } } } as unknown as Env);
      const post = (path: string, body: unknown) => device.fetch(new Request(`https://test/${path}`,
        { method: "POST", body: JSON.stringify(body) }));
      const registration = { installationId: "phone", epoch: 1, token: "0".repeat(64), environment: "production" };
      const scope = "a".repeat(64);
      const first = await (await post("register", { ...registration, scope })).json() as { lease: string };
      const fresh: PushMessage = { id: crypto.randomUUID(), scope, kind: "badge", badgeCount: 0, badgeRevision: 5, expires: Date.now() + 60_000 };
      await post("send", { scope, lease: first.lease, message: fresh });
      const old: PushMessage = { ...fresh, id: crypto.randomUUID(), kind: "completed", chatId: "one", projectId: "project",
        badgeCount: 3, badgeRevision: 2 };
      await post("send", { scope, lease: first.lease, message: old });
      expect(calls[1]).toMatchObject({ kind: "completed", badgeCount: 0, badgeRevision: 5 });
      await post("send", { scope, lease: first.lease, message: old });
      expect(calls).toHaveLength(2);
      const nextScope = "b".repeat(64);
      const next = await (await post("register", { ...registration, epoch: 2, scope: nextScope })).json() as { lease: string };
      expect(await (await post("send", { scope, lease: first.lease, message: { ...fresh, id: crypto.randomUUID() } })).json())
        .toEqual({ permanent: true });
      await post("send", { scope: nextScope, lease: next.lease, message: { ...fresh, id: crypto.randomUUID(),
        scope: nextScope, badgeCount: 4, badgeRevision: 1 } });
      expect(calls[2]).toMatchObject({ scope: nextScope, badgeCount: 4, badgeRevision: 1 });
      expect((await post("send", { scope: nextScope, lease: next.lease,
        message: { ...fresh, scope: nextScope, badgeCount: -1 } })).status).toBe(400);
    });
  });
});
