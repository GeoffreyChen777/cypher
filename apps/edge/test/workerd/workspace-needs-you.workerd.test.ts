/**
 * Workspaces reach the owner's phone.
 *
 * Why it matters: a workspace's own chat has no project, so the Worker dropped
 * every one of its events (`reason: "space"`) before the Dock rule could count
 * it, and nothing on a workspace's Needs you card (a plan or an action
 * awaiting approval, a peer answer awaiting review, a plan or routine thread
 * asking) was ever pushed. The owner's iPhone stayed silent while a workspace
 * waited on them.
 *
 * What must stay true: the workspace's chat notifies like a session, filed
 * under the workspace (`projectId` = bot id) for muting and the payload; each
 * Needs you item is ONE `input` notice of that chat, naming the item, never
 * repeated by a later sync; decided items stop counting; hidden threads that
 * are not asking, peer threads and memory passes never notify; any other
 * project-less chat still never notifies.
 */
import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it, vi } from "vitest";
import { Notifications } from "../../src/notifications/notifications";
import { defaultNotificationSettings } from "../../src/notifications/notifications-model";
import type { PushMessage } from "../../src/notifications/apns";
import type { Row } from "../../src/registry/registry-core";
import { pushEnv, row } from "./support";

type Sent = PushMessage & {
  chatId?: string;
  projectId?: string;
  workspaceId?: string;
  itemKind?: string;
  itemId?: string;
  eventKind?: string;
  sourceKind?: string;
  projectName?: string;
};

function fixture(state: DurableObjectState) {
  const start = Date.now();
  const rows = new Map<string, Row>();
  const put = (r: Row) => { rows.set(`${r.kind}/${r.id}`, r); return r; };
  put(row("bots", "ws", { id: "ws", chatId: "wschat", hostDeviceId: "host", name: "Atlas" }));
  put(row("chats", "wschat", { id: "wschat", deviceId: "host", bot: { botId: "ws", origin: "owner" } }));
  put(row("spaces", "project", {}));
  put(row("chats", "one", { deviceId: "host", spaceId: "project" }));
  put(row("chats", "routine-thread", { deviceId: "host",
    bot: { botId: "ws", origin: "routine", thread: { kind: "routine", routineId: "r" } } }));
  put(row("chats", "work-thread", { deviceId: "host",
    bot: { botId: "ws", origin: "owner", thread: { kind: "work", workId: "w" } } }));
  put(row("chats", "routine-session", { deviceId: "host", spaceId: "project",
    bot: { botId: "ws", origin: "routine", thread: { kind: "routineSession", routineId: "r2" } } }));
  put(row("chats", "peer-thread", { deviceId: "host",
    bot: { botId: "ws", origin: "peer", thread: { kind: "peer", connectionId: "c" } } }));
  put(row("chats", "memory", { deviceId: "host", spaceId: "project", memory: { kind: "consolidate" } }));
  put(row("chats", "memory-thread", { deviceId: "host", memory: { kind: "consolidate" },
    bot: { botId: "ws", origin: "routine", thread: { kind: "routine", routineId: "r" } } }));
  const sent: Sent[] = [];
  const service = new Notifications(state, pushEnv(async request => {
    sent.push((await request.json() as { message: Sent }).message);
    return Response.json({ sent: true });
  }), (kind, id) => rows.get(`${kind}/${id}`), () => {});
  // One phone, and NO session target for the workspace's chat: no phone has
  // opened the workspace yet, and no desktop has it in front.
  state.storage.sql.exec("INSERT INTO notify_kv(key,value) VALUES('recipients',?)",
    JSON.stringify([{ id: "b".repeat(64), lease: "lease", installationId: "phone", epoch: 1 }]));
  const clock = vi.spyOn(Date, "now").mockReturnValue(start);
  let now = start;
  const at = (t: number) => { now = t; clock.mockReturnValue(t); };
  const request = async (path: string, method: string, body?: unknown) => {
    const response = await service.fetch(new Request("https://test", { method,
      ...(body === undefined ? {} : { body: JSON.stringify(body) }) }), path);
    expect(response.status).toBe(200);
    return response.json() as Promise<Record<string, unknown>>;
  };
  return {
    rows, sent, service, start, at,
    restore: () => clock.mockRestore(),
    get now() { return now; },
    alerts: () => sent.filter(m => m.kind !== "badge"),
    badge: async () => (await request("settings", "GET")).badgeCount,
    settings: (body: unknown) => request("settings", "PUT", body),
    /** The host's status report for `chatId`, one second on. */
    event: (chatId: string, status: string) => {
      at(now + 1_000);
      return request("event", "POST", { chatId, deviceId: "host", status, updatedAt: now, startedAt: start });
    },
    /** A registry write of `kind/id` from `device`, merged over what is there. */
    record: (kind: string, id: string, fields: Row["fields"], device = "host") => {
      const before = rows.get(`${kind}/${id}`);
      const after = put(row(kind, id, { ...(before?.fields ?? {}), ...fields }));
      service.observe([{ before, after }], device);
      return after;
    },
    /** The same row arriving again with no earlier copy (a rebuilt registry). */
    replay: (kind: string, id: string, device = "host") => {
      service.observe([{ before: undefined, after: rows.get(`${kind}/${id}`)! }], device);
    },
    seen: (chatId: string, seenAt: number) => {
      const before = rows.get(`chats/${chatId}`)!;
      const after = put({ ...before, fields: { ...before.fields, lastSeenAt: seenAt } });
      service.observe([{ before, after }], "desktop");
    },
    flush: async () => { at(now + 11_000); await service.flush(); }
  };
}

const plan = (createdAt: number) => ({ id: "w1", botId: "ws", title: "Ship it", state: "proposed",
  chatId: "wschat", createdAt, steps: [] });

describe("a workspace's own chat", () => {
  it("notifies like a session, filed under the workspace", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("ws-own-chat")), async (_, state) => {
      const f = fixture(state);
      try {
        await f.event("wschat", "working");
        expect(await f.event("wschat", "awaitingInput")).toEqual({ ok: true, queued: true });
        expect(await f.badge()).toBe(1);
        await f.flush();
        expect(f.alerts()).toEqual([expect.objectContaining({
          chatId: "wschat", projectId: "ws", workspaceId: "ws", kind: "input", badgeCount: 1 })]);
        expect(f.alerts()[0]).not.toHaveProperty("itemKind");

        // Finishing a turn notifies too (the registry mirror path).
        f.at(f.now + 60_000);
        const asking = row("sessions", "wschat", { chatId: "wschat", deviceId: "host", status: "working",
          startedAt: f.now - 60_000, updatedAt: f.now - 1 });
        const done = row("sessions", "wschat", { ...asking.fields, status: "idle", updatedAt: f.now });
        f.rows.set("sessions/wschat", done);
        f.service.observe([{ before: asking, after: done }], "host");
        await f.flush();
        expect(f.alerts().map(m => [m.chatId, m.kind])).toEqual([["wschat", "input"], ["wschat", "completed"]]);

        // Muting the workspace (its bot id is a valid muted "project").
        await f.settings({ ...defaultNotificationSettings(), mutedProjects: ["ws"] });
        expect(await f.badge()).toBe(0);
        await f.event("wschat", "working");
        await f.event("wschat", "awaitingInput");
        await f.flush();
        expect(f.alerts()).toHaveLength(2);
      } finally { f.restore(); }
    });
  });

  it("other project-less chats still never notify", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("ws-projectless")), async (_, state) => {
      const f = fixture(state);
      try {
        f.rows.set("chats/loose", row("chats", "loose", { deviceId: "host" }));
        // An owner chat marker whose workspace is gone, or names another chat.
        f.rows.set("chats/orphan", row("chats", "orphan", { deviceId: "host", bot: { botId: "gone" } }));
        f.rows.set("chats/impostor", row("chats", "impostor", { deviceId: "host", bot: { botId: "ws" } }));
        for (const id of ["loose", "orphan", "impostor"]) {
          expect(await f.event(id, "awaitingInput")).toEqual({ ok: true, ignored: true, reason: "space" });
        }
        await f.flush();
        expect(f.alerts()).toHaveLength(0);
        expect(await f.badge()).toBe(0);
      } finally { f.restore(); }
    });
  });
});

describe("Needs you", () => {
  it("a plan awaiting approval is one input notice naming it, not repeated on resync", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("ws-plan")), async (_, state) => {
      const f = fixture(state);
      try {
        f.record("botWork", "w1", plan(f.now));
        expect(await f.badge()).toBe(1);
        // Later syncs of the same waiting plan: an edit, the same row again
        // with no earlier copy, an owner device re-pushing it.
        f.at(f.now + 1_000);
        f.record("botWork", "w1", { title: "Ship it today" });
        f.replay("botWork", "w1");
        f.record("botWork", "w1", { title: "Ship it today" }, "phone");
        await f.flush();
        await f.flush();
        expect(f.alerts()).toEqual([expect.objectContaining({ chatId: "wschat", projectId: "ws",
          workspaceId: "ws", kind: "input", itemKind: "plan", itemId: "w1", badgeCount: 1 })]);
        // Approved anywhere: it stops counting.
        f.record("botWork", "w1", { decision: { approve: true, at: f.now } }, "phone");
        expect(await f.badge()).toBe(0);
        f.record("botWork", "w1", { state: "running", startedAt: f.now });
        f.replay("botWork", "w1");
        await f.flush();
        expect(f.alerts()).toHaveLength(1);
      } finally { f.restore(); }
    });
  });

  it("only the workspace's host proposes, and an old row is a baseline", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("ws-plan-baseline")), async (_, state) => {
      const f = fixture(state);
      try {
        f.record("botWork", "w1", plan(f.now), "phone");
        f.record("botWork", "w2", { ...plan(f.now - 9 * 3_600_000), id: "w2" });
        f.record("botWork", "w3", { ...plan(f.now), id: "w3", botId: "gone" });
        await f.flush();
        expect(f.alerts()).toHaveLength(0);
        expect(await f.badge()).toBe(0);
      } finally { f.restore(); }
    });
  });

  it("a plan decided inside the alert delay is never sent", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("ws-plan-withdrawn")), async (_, state) => {
      const f = fixture(state);
      try {
        f.record("botWork", "w1", plan(f.now));
        f.at(f.now + 3_000);
        f.record("botWork", "w1", { decision: { approve: false, at: f.now } }, "phone");
        await f.flush();
        expect(f.alerts()).toHaveLength(0);
        expect(await f.badge()).toBe(0);
      } finally { f.restore(); }
    });
  });

  it("a pending approval and a review draft, each once", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("ws-approval-review")), async (_, state) => {
      const f = fixture(state);
      try {
        f.record("botApprovals", "a1", { id: "a1", botId: "ws", threadChatId: "work-thread",
          action: "Start a session in web", reason: "Coordinate", createdAt: f.now, state: "pending" });
        await f.flush();
        f.record("botApprovals", "a1", { action: "Start a session in web: fix" });
        await f.flush();
        expect(f.alerts().map(m => [m.chatId, m.projectId, m.kind, m.itemKind, m.itemId]))
          .toEqual([["wschat", "ws", "input", "approval", "a1"]]);

        // An incoming question is not the owner's until its answer is drafted.
        const exchange = { id: "x1", botId: "ws", connectionId: "c", direction: "incoming",
          question: "?", state: "working", askedAt: f.now };
        f.record("botExchanges", "x1", exchange);
        f.record("botExchanges", "x2", { ...exchange, id: "x2", direction: "outgoing", state: "awaitingReview" });
        await f.flush();
        expect(f.alerts()).toHaveLength(1);
        f.record("botExchanges", "x1", { state: "awaitingReview", answer: "draft" });
        f.record("botExchanges", "x1", { answer: "draft, edited by the host" });
        await f.flush();
        await f.flush();
        expect(f.alerts().map(m => [m.itemKind, m.itemId])).toEqual([["approval", "a1"], ["review", "x1"]]);
        expect(await f.badge()).toBe(1); // both wait in one chat: one unread conversation
        const claims = () => [...state.storage.sql.exec("SELECT key FROM notify_kv WHERE key LIKE 'needs:%' ORDER BY key")]
          .map(r => r.key);
        expect(claims()).toEqual(["needs:approval:a1", "needs:review:x1"]);
        // The review is the chat's unread mark now; deciding the older
        // approval leaves it, sending the review clears it.
        f.record("botApprovals", "a1", { decision: { approve: true, at: f.now } }, "phone");
        expect(await f.badge()).toBe(1);
        f.record("botExchanges", "x1", { review: { send: true, at: f.now } }, "phone");
        expect(await f.badge()).toBe(0);
        // A decided item's claim is dropped (it can never wait again), and so
        // is a waiting one's when its host prunes the row.
        expect(claims()).toEqual([]);
        f.record("botApprovals", "a2", { ...f.rows.get("botApprovals/a1")!.fields, id: "a2", decision: null });
        expect(claims()).toEqual(["needs:approval:a2"]);
        expect(await f.badge()).toBe(1);
        f.service.observe([{ before: f.rows.get("botApprovals/a2"),
          after: { ...f.rows.get("botApprovals/a2")!, deleted: true, fields: {} } }], "host");
        expect(claims()).toEqual([]);
        expect(await f.badge()).toBe(0);
      } finally { f.restore(); }
    });
  });

  it.each(["routine-thread", "work-thread", "routine-session"])("a %s asking notifies its workspace's chat", async thread => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName(`ws-asking-${thread}`)), async (_, state) => {
      const f = fixture(state);
      try {
        await f.event(thread, "working");
        expect(await f.event(thread, "awaitingInput")).toEqual({ ok: true, queued: true });
        // The registry mirror of the same question is a duplicate.
        const working = row("sessions", thread, { chatId: thread, deviceId: "host", status: "working",
          startedAt: f.start, updatedAt: f.now - 1 });
        const asking = row("sessions", thread, { ...working.fields, status: "awaitingInput", updatedAt: f.now });
        f.rows.set(`sessions/${thread}`, asking);
        f.service.observe([{ before: working, after: asking }], "host");
        await f.flush();
        expect(f.alerts()).toEqual([expect.objectContaining({ chatId: "wschat", projectId: "ws",
          workspaceId: "ws", kind: "input", itemKind: "asking", itemId: thread })]);
        expect(await f.badge()).toBe(1);
        // Answered (the thread works again): it stops counting.
        f.rows.set(`sessions/${thread}`, row("sessions", thread, { ...asking.fields, status: "working" }));
        await f.event(thread, "working");
        expect(await f.badge()).toBe(0);
        // Its next question is new.
        f.rows.set(`sessions/${thread}`, asking);
        await f.event(thread, "awaitingInput");
        await f.flush();
        expect(f.alerts().map(m => m.itemId)).toEqual([thread, thread]);
      } finally { f.restore(); }
    });
  });

  it("hidden threads that are not asking, peer threads and memory passes never notify", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("ws-quiet-threads")), async (_, state) => {
      const f = fixture(state);
      try {
        for (const status of ["working", "idle", "working", "errored"]) {
          expect(await f.event("routine-thread", status)).not.toHaveProperty("queued");
        }
        for (const id of ["peer-thread", "memory", "memory-thread"]) {
          for (const status of ["working", "awaitingInput", "idle"]) {
            expect(await f.event(id, status)).toEqual({ ok: true, ignored: true, reason: "hidden" });
          }
        }
        await f.flush();
        expect(f.alerts()).toHaveLength(0);
        expect(await f.badge()).toBe(0);
      } finally { f.restore(); }
    });
  });
});

describe("the badge counts conversations, as the Dock does", () => {
  it("everything a workspace waits on is its one chat, and a plan outranks the turn that proposed it", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("ws-badge")), async (_, state) => {
      const f = fixture(state);
      try {
        // A project session finished.
        await f.event("one", "working");
        f.at(f.now + 60_000);
        await f.event("one", "idle");
        expect(await f.badge()).toBe(1);
        // The workspace proposes a plan, then its turn ends.
        await f.event("wschat", "working");
        f.at(f.now + 60_000);
        f.record("botWork", "w1", plan(f.now));
        expect(await f.event("wschat", "idle")).toEqual({ ok: true, superseded: true });
        expect(await f.badge()).toBe(2);
        // A routine thread asks too: still the same chat.
        await f.event("routine-thread", "working");
        await f.event("routine-thread", "awaitingInput");
        expect(await f.badge()).toBe(2);
        await f.flush();
        // "one" has no session target here, so only the workspace's alert goes out.
        expect(f.alerts().map(m => [m.chatId, m.kind, m.itemKind])).toEqual([["wschat", "input", "asking"]]);
        // The plan's mark was replaced by the question's: deciding the plan
        // keeps the chat counted while the thread still asks.
        f.record("botWork", "w1", { decision: { approve: true, at: f.now } }, "phone");
        expect(await f.badge()).toBe(2);
        // Opening the workspace's chat on any device reads it.
        f.seen("wschat", f.now + 1_000);
        expect(await f.badge()).toBe(1);
      } finally { f.restore(); }
    });
  });
});

describe("parallel open topics", () => {
  it("notifies for every open owner topic and routes topic-scoped plans, approvals, asks, and routines to their topic", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("ws-parallel-topics")), async (_, state) => {
      const f = fixture(state);
      try {
        // Primary open topic + secondary open topic + closed topic + range segment.
        f.rows.set("botSegments/wschat", row("botSegments", "wschat", { id: "wschat", botId: "ws", chatId: "wschat", state: "open" }));
        f.rows.set("botSegments/topic-2", row("botSegments", "topic-2", { id: "topic-2", botId: "ws", chatId: "topic-2", state: "open" }));
        f.rows.set("chats/topic-2", row("chats", "topic-2", { id: "topic-2", deviceId: "host",
          bot: { botId: "ws", origin: "owner", thread: { kind: "main" } } }));
        f.rows.set("botSegments/topic-closed", row("botSegments", "topic-closed", { id: "topic-closed", botId: "ws", chatId: "topic-closed", state: "closed" }));
        f.rows.set("chats/topic-closed", row("chats", "topic-closed", { id: "topic-closed", deviceId: "host",
          bot: { botId: "ws", origin: "owner", thread: { kind: "main" } } }));
        f.rows.set("botSegments/topic-range", row("botSegments", "topic-range", { id: "topic-range", botId: "ws", chatId: "topic-range", state: "open",
          range: { from: "e1", to: "e2" } }));
        f.rows.set("chats/topic-range", row("chats", "topic-range", { id: "topic-range", deviceId: "host",
          bot: { botId: "ws", origin: "owner", thread: { kind: "main" } } }));

        // Closed and range topics are still ignored.
        expect(await f.event("topic-closed", "awaitingInput")).toEqual({ ok: true, ignored: true, reason: "space" });
        expect(await f.event("topic-range", "awaitingInput")).toEqual({ ok: true, ignored: true, reason: "space" });

        // Secondary open topic notifies for its own turns & asks (no longer ignored: "space").
        await f.event("topic-2", "working");
        f.at(f.now + 40_000);
        expect(await f.event("topic-2", "idle")).toEqual({ ok: true, queued: true });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({
          chatId: "topic-2", projectId: "ws", workspaceId: "ws",
          kind: "completed", eventKind: "topic_replied", sourceKind: "topic"
        });
        expect(f.alerts().at(-1)?.projectName).toBeUndefined();

        // Topic-scoped plan proposal, plan approval, plan work thread ask, and plan-started session ask all route to topic-2.
        f.record("botWork", "w2", { id: "w2", botId: "ws", title: "Topic plan", state: "proposed", chatId: "topic-2", createdAt: f.now });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({
          chatId: "topic-2", workspaceId: "ws", eventKind: "plan_proposed", sourceKind: "plan", itemKind: "plan", itemId: "w2"
        });
        f.record("botWork", "w2", { decision: { approve: true, at: f.now }, state: "running" });

        f.record("botApprovals", "a2", { id: "a2", botId: "ws", threadChatId: "topic-2", workId: "w2", state: "pending", createdAt: f.now });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({
          chatId: "topic-2", workspaceId: "ws", eventKind: "bot_approval", sourceKind: "plan", itemKind: "approval", itemId: "a2"
        });
        f.record("botApprovals", "a2", { decision: { approve: true, at: f.now } });

        f.rows.set("chats/work-thread-2", row("chats", "work-thread-2", { deviceId: "host",
          bot: { botId: "ws", origin: "owner", thread: { kind: "work", workId: "w2" } } }));
        await f.event("work-thread-2", "working");
        f.at(f.now + 1_000);
        const askRes = await f.service.fetch(new Request("https://test", {
          method: "POST",
          body: JSON.stringify({
            chatId: "work-thread-2", deviceId: "host", status: "awaitingInput", updatedAt: f.now, startedAt: f.start,
            asking: { requestId: "req-w2", permission: "access" }
          })
        }), "event");
        expect(await askRes.json()).toEqual({ ok: true, queued: true });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({
          chatId: "topic-2", workspaceId: "ws", eventKind: "permission_access", sourceKind: "plan", itemKind: "asking", itemId: "work-thread-2"
        });
        await f.event("work-thread-2", "working");

        // Topic-scoped routine routes to topic-2 while open; when topic-2 closes, falls back to wschat.
        f.rows.set("botRoutines/r-t2", row("botRoutines", "r-t2", {
          id: "r-t2", botId: "ws", topicChatId: "topic-2", schedule: { kind: "interval", minutes: 30 }
        }));
        f.record("botRoutines", "r-t2", { lastRun: { at: f.now - 1_000, endedAt: f.now, outcome: "done" } });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({
          chatId: "topic-2", workspaceId: "ws", eventKind: "routine_completed", sourceKind: "routine", itemKind: "routine", itemId: "r-t2"
        });

        // Viewing wschat on iOS does NOT suppress topic-2; viewing topic-2 DOES suppress topic-2.
        await f.service.fetch(new Request("https://test", {
          method: "POST",
          body: JSON.stringify({ clientId: "phone", platform: "ios", foreground: true, sequence: 1, interactionAgeMs: 0, chatId: "wschat" })
        }), "activity");
        f.record("botWork", "w2", { state: "done", endedAt: f.now });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({
          chatId: "topic-2", eventKind: "plan_completed", sourceKind: "plan", itemKind: "plan", itemId: "w2"
        });

        await f.service.fetch(new Request("https://test", {
          method: "POST",
          body: JSON.stringify({ clientId: "phone", platform: "ios", foreground: true, sequence: 2, interactionAgeMs: 0, chatId: "topic-2" })
        }), "activity");
        const countBeforeViewed = f.alerts().length;
        f.record("botRoutines", "r-t2", { lastRun: { at: f.now + 500, endedAt: f.now + 1_000, outcome: "done" } });
        await f.flush();
        expect(f.alerts()).toHaveLength(countBeforeViewed);

        // Close topic-2 -> future notice for a routine referencing topic-2 falls back to wschat.
        await f.service.fetch(new Request("https://test", {
          method: "POST",
          body: JSON.stringify({ clientId: "phone", platform: "ios", foreground: true, sequence: 3, interactionAgeMs: 0, chatId: null })
        }), "activity");
        f.record("botSegments", "topic-2", { state: "closed" });
        f.record("botRoutines", "r-t2", { lastRun: { at: f.now + 2_000, endedAt: f.now + 2_500, outcome: "done" } });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({
          chatId: "wschat", workspaceId: "ws", eventKind: "routine_completed", itemKind: "routine", itemId: "r-t2"
        });
      } finally { f.restore(); }
    });
  });
});

describe("direct botWork outcomes", () => {
  it("emits plan_completed, plan_failed, and plan_stopped directly, exempt from SHORT_RUN_MS, and clears via lastSeenAt", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("ws-work-outcomes")), async (_, state) => {
      const f = fixture(state);
      try {
        // Baseline (before: undefined), non-host, stale endedAt, and cancelled stay quiet.
        f.record("botWork", "w-base", { id: "w-base", botId: "ws", chatId: "wschat", state: "done", endedAt: f.now });
        f.rows.set("botWork/w-other-dev", row("botWork", "w-other-dev", { id: "w-other-dev", botId: "ws", chatId: "wschat", state: "running" }));
        f.record("botWork", "w-other-dev", { state: "done", endedAt: f.now }, "phone");
        f.rows.set("botWork/w-stale", row("botWork", "w-stale", { id: "w-stale", botId: "ws", chatId: "wschat", state: "running" }));
        f.record("botWork", "w-stale", { state: "done", endedAt: f.now - 400_000 });
        f.rows.set("botWork/w-cancel", row("botWork", "w-cancel", { id: "w-cancel", botId: "ws", chatId: "wschat", state: "proposed" }));
        f.record("botWork", "w-cancel", { state: "cancelled", endedAt: f.now });
        await f.flush();
        expect(f.alerts()).toHaveLength(0);
        expect(await f.badge()).toBe(0);

        // Quick 1s plan done -> plan_completed (exempt from SHORT_RUN_MS, NOT dropped by itemPending).
        f.rows.set("botWork/w-done", row("botWork", "w-done", { id: "w-done", botId: "ws", chatId: "wschat", state: "running", startedAt: f.now - 1_000 }));
        f.record("botWork", "w-done", { state: "done", endedAt: f.now });
        expect(await f.badge()).toBe(1);
        await f.flush();
        expect(f.alerts()).toEqual([expect.objectContaining({
          chatId: "wschat", workspaceId: "ws", kind: "completed",
          eventKind: "plan_completed", sourceKind: "plan", itemKind: "plan", itemId: "w-done"
        })]);
        // Unread survives flush until botWork.lastSeenAt advances past endedAt.
        expect(await f.badge()).toBe(1);
        f.record("botWork", "w-done", { lastSeenAt: f.now }, "phone");
        expect(await f.badge()).toBe(0);

        // Plan stopped inside delay withdrawn if botWork.lastSeenAt advances before flush.
        f.rows.set("botWork/w-stop", row("botWork", "w-stop", { id: "w-stop", botId: "ws", chatId: "wschat", state: "running" }));
        f.record("botWork", "w-stop", { state: "stopped", endedAt: f.now });
        expect(await f.badge()).toBe(1);
        f.record("botWork", "w-stop", { lastSeenAt: f.now + 100 }, "desktop");
        await f.flush();
        expect(f.alerts()).toHaveLength(1);
        expect(await f.badge()).toBe(0);

        // Plan failed -> plan_failed, cleared by chats.lastSeenAt.
        f.rows.set("botWork/w-fail", row("botWork", "w-fail", { id: "w-fail", botId: "ws", chatId: "wschat", state: "running" }));
        f.record("botWork", "w-fail", { state: "failed", endedAt: f.now });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({
          kind: "failed", eventKind: "plan_failed", sourceKind: "plan", itemKind: "plan", itemId: "w-fail"
        });
        expect(await f.badge()).toBe(1);
        f.seen("wschat", f.now + 100);
        expect(await f.badge()).toBe(0);
      } finally { f.restore(); }
    });
  });
});

describe("direct botRoutines outcomes & reminders", () => {
  it("handles once reminders, topic routines, standing routines (default quiet & opt-in), failures, and project routines", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("ws-routine-outcomes")), async (_, state) => {
      const f = fixture(state);
      try {
        // 1. Standing workspace routine completion is silent by default (standingRoutines: false).
        f.rows.set("botRoutines/r-stand", row("botRoutines", "r-stand", {
          id: "r-stand", botId: "ws", schedule: { kind: "daily", time: "09:00" }
        }));
        f.record("botRoutines", "r-stand", { lastRun: { at: f.now - 1_000, endedAt: f.now, outcome: "done" } });
        await f.flush();
        expect(f.alerts()).toHaveLength(0);
        expect(await f.badge()).toBe(0);

        // Standing routine FAILURE still notifies under default settings!
        f.record("botRoutines", "r-stand", { lastRun: { at: f.now + 100, endedAt: f.now + 500, outcome: "failed" } });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({
          chatId: "wschat", workspaceId: "ws", kind: "failed",
          eventKind: "routine_failed", sourceKind: "routine", itemKind: "routine", itemId: "r-stand"
        });
        expect(await f.badge()).toBe(1);
        // Cleared by botRoutines.lastSeenRunAt (and editing lastSeenRunAt does not re-emit).
        f.record("botRoutines", "r-stand", { lastSeenRunAt: f.now }, "phone");
        expect(await f.badge()).toBe(0);

        // 2. Opting into standingRoutines allows standing routine completions (even when completed: false, short run).
        f.at(f.now + 5_000);
        await f.settings({ ...defaultNotificationSettings(), completed: false, standingRoutines: true });
        f.record("botRoutines", "r-stand", { lastRun: { at: f.now - 200, endedAt: f.now, outcome: "done" } });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({
          kind: "completed", eventKind: "routine_completed", sourceKind: "routine", itemKind: "routine", itemId: "r-stand"
        });
        f.record("botRoutines", "r-stand", { lastSeenRunAt: f.now }, "desktop");
        expect(await f.badge()).toBe(0);

        // 3. Topic-scoped routine requires completed (NOT standingRoutines).
        f.rows.set("botSegments/topic-r", row("botSegments", "topic-r", { id: "topic-r", botId: "ws", chatId: "topic-r", state: "open" }));
        f.rows.set("chats/topic-r", row("chats", "topic-r", { id: "topic-r", deviceId: "host", bot: { botId: "ws", origin: "owner" } }));
        f.rows.set("botRoutines/r-topic", row("botRoutines", "r-topic", {
          id: "r-topic", botId: "ws", topicChatId: "topic-r", schedule: { kind: "interval", minutes: 30 }
        }));
        // completed is still false, standingRoutines is true -> topic routine is gated off!
        f.record("botRoutines", "r-topic", { lastRun: { at: f.now, endedAt: f.now + 500, outcome: "done" } });
        await f.flush();
        expect(f.alerts()).toHaveLength(2);
        // Flip completed: true, standingRoutines: false -> topic routine notifies under topic-r!
        await f.settings({ ...defaultNotificationSettings(), completed: true, standingRoutines: false });
        f.record("botRoutines", "r-topic", { lastRun: { at: f.now + 1_000, endedAt: f.now + 1_500, outcome: "done" } });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({
          chatId: "topic-r", workspaceId: "ws", kind: "completed",
          eventKind: "routine_completed", sourceKind: "routine", itemKind: "routine", itemId: "r-topic"
        });
        f.seen("topic-r", f.now + 2_000);

        // 4. Once reminder notifies even when completed: false, failed: false, input: false, standingRoutines: false, and short run!
        await f.settings({ ...defaultNotificationSettings(), completed: false, failed: false, input: false, standingRoutines: false });
        f.rows.set("botRoutines/r-rem", row("botRoutines", "r-rem", {
          id: "r-rem", botId: "ws", schedule: { kind: "once", at: "2026-12-27T09:00" }
        }));
        f.record("botRoutines", "r-rem", { lastRun: { at: f.now, endedAt: f.now + 200, outcome: "done" } });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({
          chatId: "wschat", workspaceId: "ws", kind: "completed",
          eventKind: "reminder", sourceKind: "routine", itemKind: "routine", itemId: "r-rem"
        });
        expect(await f.badge()).toBe(1);
        // Muting workspace drops the reminder badge and suppresses future reminders.
        await f.settings({ ...defaultNotificationSettings(), mutedProjects: ["ws"] });
        expect(await f.badge()).toBe(0);
        f.record("botRoutines", "r-rem", { lastRun: { at: f.now + 1_000, endedAt: f.now + 1_200, outcome: "done" } });
        await f.flush();
        expect(f.alerts()).toHaveLength(4);

        // 5. Project routine hosted on its space's deviceId emits when reported by that device, not non-hosts.
        await f.settings({ ...defaultNotificationSettings(), standingRoutines: true });
        f.rows.set("spaces/remote-proj", row("spaces", "remote-proj", { deviceId: "mac-b" }));
        f.rows.set("botRoutines/r-proj", row("botRoutines", "r-proj", {
          id: "r-proj", botId: "ws", target: { kind: "project", spaceId: "remote-proj" },
          schedule: { kind: "manual" }
        }));
        f.record("botRoutines", "r-proj", { lastRun: { at: f.now, endedAt: f.now + 500, outcome: "done" } }, "phone");
        await f.flush();
        expect(f.alerts()).toHaveLength(4);
        f.record("botRoutines", "r-proj", { lastRun: { at: f.now + 1_000, endedAt: f.now + 1_500, outcome: "done" } }, "mac-b");
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({
          eventKind: "routine_completed", sourceKind: "routine", itemKind: "routine", itemId: "r-proj"
        });
      } finally { f.restore(); }
    });
  });
});

describe("non-displacement and 60s follow-up topic_replied dedupe", () => {
  it("never lets plan/routine/topic outcomes displace a pending Needs-you input notice", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("ws-non-displace")), async (_, state) => {
      const f = fixture(state);
      try {
        // Pending Needs-you plan proposal on wschat.
        f.record("botWork", "w-pending", plan(f.now));
        // Another plan fails, a reminder finishes, and wschat errors while w-pending is inside its delay.
        f.rows.set("botWork/w-other", row("botWork", "w-other", { id: "w-other", botId: "ws", chatId: "wschat", state: "running" }));
        f.record("botWork", "w-other", { state: "failed", endedAt: f.now });
        f.rows.set("botRoutines/r-rem", row("botRoutines", "r-rem", { id: "r-rem", botId: "ws", schedule: { kind: "once", at: "2026-12-27T09:00" } }));
        f.record("botRoutines", "r-rem", { lastRun: { at: f.now, endedAt: f.now + 100, outcome: "done" } });
        await f.event("wschat", "working");
        expect(await f.event("wschat", "errored")).toEqual({ ok: true, superseded: true });
        await f.flush();
        expect(f.alerts()).toEqual([expect.objectContaining({
          chatId: "wschat", kind: "input", eventKind: "plan_proposed", itemKind: "plan", itemId: "w-pending"
        })]);
      } finally { f.restore(); }
    });
  });

  it("suppresses follow-up topic_replied within 60s of plan/routine/reminder on the same topic only", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("ws-followup-dedupe")), async (_, state) => {
      const f = fixture(state);
      try {
        f.rows.set("botSegments/wschat", row("botSegments", "wschat", { id: "wschat", botId: "ws", chatId: "wschat", state: "open" }));
        f.rows.set("botSegments/topic-2", row("botSegments", "topic-2", { id: "topic-2", botId: "ws", chatId: "topic-2", state: "open" }));
        f.rows.set("chats/topic-2", row("chats", "topic-2", { id: "topic-2", deviceId: "host", bot: { botId: "ws", origin: "owner" } }));

        // Plan completes on wschat -> emits plan_completed.
        f.rows.set("botWork/w1", row("botWork", "w1", { id: "w1", botId: "ws", chatId: "wschat", state: "running" }));
        f.record("botWork", "w1", { state: "done", endedAt: f.now });
        await f.flush();
        expect(f.alerts().map(m => [m.chatId, m.eventKind])).toEqual([["wschat", "plan_completed"]]);

        // Follow-up agent summary turn on wschat finishes 35s after plan_completed -> suppressed!
        await f.event("wschat", "working");
        f.at(f.now + 35_000);
        expect(await f.event("wschat", "idle")).toEqual({ ok: true, superseded: true });
        await f.flush();
        expect(f.alerts()).toHaveLength(1);

        // A different open topic (topic-2) is NOT suppressed within that 60s window!
        await f.event("topic-2", "working");
        f.at(f.now + 1_000);
        const t2Done = await f.service.fetch(new Request("https://test", {
          method: "POST",
          body: JSON.stringify({ chatId: "topic-2", deviceId: "host", status: "idle", updatedAt: f.now, startedAt: f.now - 40_000 })
        }), "event");
        expect(await t2Done.json()).toEqual({ ok: true, queued: true });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({ chatId: "topic-2", eventKind: "topic_replied" });

        // Reminder on wschat -> suppresses topic_replied (even via registry mirror), but NOT topic_failed or input!
        f.rows.set("botRoutines/r-rem", row("botRoutines", "r-rem", { id: "r-rem", botId: "ws", schedule: { kind: "once", at: "2026-12-27T09:00" } }));
        f.record("botRoutines", "r-rem", { lastRun: { at: f.now, endedAt: f.now, outcome: "done" } });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({ chatId: "wschat", eventKind: "reminder" });

        // Mirror topic_replied within 60s -> suppressed.
        const wWork = row("sessions", "wschat", { chatId: "wschat", deviceId: "host", status: "working", startedAt: f.now - 40_000, updatedAt: f.now - 1 });
        const wIdle = row("sessions", "wschat", { ...wWork.fields, status: "idle", updatedAt: f.now });
        f.rows.set("sessions/wschat", wIdle);
        f.service.observe([{ before: wWork, after: wIdle }], "host");
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({ eventKind: "reminder" });

        // topic_failed within 60s -> NOT suppressed.
        await f.event("wschat", "working");
        expect(await f.event("wschat", "errored")).toEqual({ ok: true, queued: true });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({ chatId: "wschat", eventKind: "topic_failed" });

        // After 60s passes, a new topic_replied on wschat notifies normally.
        f.at(f.now + 70_000);
        await f.event("wschat", "working");
        f.at(f.now + 1_000);
        const after60 = await f.service.fetch(new Request("https://test", {
          method: "POST",
          body: JSON.stringify({ chatId: "wschat", deviceId: "host", status: "idle", updatedAt: f.now, startedAt: f.now - 40_000 })
        }), "event");
        expect(await after60.json()).toEqual({ ok: true, queued: true });
        await f.flush();
        expect(f.alerts().at(-1)).toMatchObject({ chatId: "wschat", eventKind: "topic_replied" });
      } finally { f.restore(); }
    });
  });
});
