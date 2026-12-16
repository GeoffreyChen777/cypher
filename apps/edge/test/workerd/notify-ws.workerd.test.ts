/**
 * N2: capability-gated notification `event` and `activity` reports over the
 * RegistryRoom WebSocket (`t: "notify"` → `t: "notified"`).
 *
 * What must stay true:
 * - Only sockets that declare `"notify"` in `hello.caps` receive `notify: true`
 *   in `state` and may send `t: "notify"` frames.
 * - Older / non-`notify` sockets never receive `notify: true` and get
 *   `{ t: "error", code: "bad_frame" }` if they send `notify`.
 * - `event` and `activity` over WS run the exact same validation, claim dedupe,
 *   seen/unread clearing and reply shaping as HTTP `/notifications/*`.
 * - Replies go to the sender socket ONLY.
 * - An invalid notify body returns `{ t: "notified", id, status: 400, body: { error: "invalid_request" } }`
 *   without closing the socket.
 */
import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it, vi } from "vitest";
import { AUTH_USER_HEADER, type Env } from "../../src/env";
import { RegistryRoom } from "../../src/registry/registry-room";
import { bump, until } from "./e2e-support";
import { APNS_TEST_ENV, peer, seedRecipient } from "./support";

const ENV = { ...APNS_TEST_ENV, PUSH_DEVICES: {} as DurableObjectNamespace } as unknown as Env;
const at = (i: number) => `1788998400000-${String(i).padStart(6, "0")}-host`;

const httpReq = (path: string, body: unknown) => new Request(`https://registry${path}`, {
  method: "POST",
  headers: { [AUTH_USER_HEADER]: "u", "content-type": "application/json" },
  body: JSON.stringify(body)
});

async function seedChat(room: RegistryRoom, i: number, id: string, fields: Record<string, unknown>) {
  const res = await room.fetch(httpReq("/push?device=host", {
    batch: `b${i}`, ops: [{ kind: "chats", id, op: "upsert", hlc: at(i), set: fields }]
  }));
  expect(res.status).toBe(200);
}

async function seedSpace(room: RegistryRoom, i: number, id: string) {
  const res = await room.fetch(httpReq("/push?device=host", {
    batch: `s${i}`, ops: [{ kind: "spaces", id, op: "upsert", hlc: at(i), set: { id, path: "/tmp" } }]
  }));
  expect(res.status).toBe(200);
}

const parseFrames = (frames: string[]) => frames.map(f => JSON.parse(f) as Record<string, unknown>);

describe("RegistryRoom WebSocket notify (N2)", () => {
  it("capability-gates state.notify and rejects notify frames before hello or without notify cap", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("notify-ws-caps")), async (_, state) => {
      const room = new RegistryRoom(state, ENV);
      const unready = peer("unready");
      unready.ws.serializeAttachment({ userId: "u", device: "unready" });
      await room.webSocketMessage(unready.ws, JSON.stringify({
        t: "notify", id: "n0", path: "activity", body: {}
      }));
      expect(parseFrames(unready.frames)).toEqual([
        expect.objectContaining({ t: "error", code: "bad_frame" })
      ]);

      const plain = peer("plain");
      await room.webSocketMessage(plain.ws, JSON.stringify({
        t: "hello", cursor: null, device: "plain", caps: ["trust", "e2e1"]
      }));
      const plainState = parseFrames(plain.frames).find(f => f.t === "state")!;
      expect(plainState).not.toHaveProperty("notify");

      await room.webSocketMessage(plain.ws, JSON.stringify({
        t: "notify", id: "n1", path: "activity", body: {
          clientId: "plain", platform: "desktop", foreground: true,
          sequence: 1, interactionAgeMs: 0, chatId: null
        }
      }));
      expect(parseFrames(plain.frames).at(-1)).toMatchObject({ t: "error", code: "bad_frame" });

      const capable = peer("capable");
      await room.webSocketMessage(capable.ws, JSON.stringify({
        t: "hello", cursor: null, device: "capable", caps: ["trust", "notify"]
      }));
      const capableState = parseFrames(capable.frames).find(f => f.t === "state")!;
      expect(capableState.notify).toBe(true);
    });
  });

  it("matches HTTP event behavior, shares claim dedupe, and replies only to sender", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("notify-ws-event")), async (_, state) => {
      const start = Date.now();
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      const sender = peer("host");
      const bystander = peer("other");
      const room = new RegistryRoom(
        new Proxy(state, { get(t, k) {
          if (k === "getWebSockets") return () => [sender.ws, bystander.ws];
          const v = Reflect.get(t, k, t);
          return typeof v === "function" ? v.bind(t) : v;
        } }) as DurableObjectState, ENV);
      try {
        await room.webSocketMessage(sender.ws, JSON.stringify({
          t: "hello", cursor: null, device: "host", caps: ["notify"]
        }));
        await room.webSocketMessage(bystander.ws, JSON.stringify({
          t: "hello", cursor: null, device: "other", caps: ["notify"]
        }));
        const bystanderBaseline = bystander.frames.length;

        seedRecipient(state.storage.sql, start);
        await seedSpace(room, 1, "space-a");
        await seedChat(room, 2, "live", { id: "live", deviceId: "host", spaceId: "space-a" });
        await seedChat(room, 3, "hidden", {
          id: "hidden", deviceId: "host", spaceId: "space-a", memory: { kind: "consolidate" }
        });

        const wsNotify = async (id: string, path: string, body: unknown) => {
          const before = sender.frames.length;
          await room.webSocketMessage(sender.ws, JSON.stringify({ t: "notify", id, path, body }));
          return JSON.parse(sender.frames[before]!) as Record<string, unknown>;
        };

        // Ignored reasons match HTTP exactly.
        const missingReply = await wsNotify("e1", "event", {
          chatId: "missing", deviceId: "host", status: "working", startedAt: start, updatedAt: start, subagents: []
        });
        expect(missingReply).toEqual({
          t: "notified", id: "e1", status: 200, body: { ok: true, ignored: true, reason: "chat" }
        });

        const hiddenReply = await wsNotify("e2", "event", {
          chatId: "hidden", deviceId: "host", status: "working", startedAt: start, updatedAt: start, subagents: []
        });
        expect(hiddenReply).toEqual({
          t: "notified", id: "e2", status: 200, body: { ok: true, ignored: true, reason: "hidden" }
        });

        // Working → awaitingInput via WS queues the notice.
        expect(await wsNotify("e3", "event", {
          chatId: "live", deviceId: "host", status: "working", startedAt: start - 60_000, updatedAt: start
        })).toEqual({ t: "notified", id: "e3", status: 200, body: { ok: true } });

        expect(await wsNotify("e4", "event", {
          chatId: "live", deviceId: "host", status: "awaitingInput", startedAt: start - 60_000, updatedAt: start + 1
        })).toEqual({ t: "notified", id: "e4", status: 200, body: { ok: true, queued: true } });

        // Replaying the same transition over HTTP hits the exact same dedupe/stale state.
        const httpStale = await room.fetch(httpReq("/notifications/event", {
          chatId: "live", deviceId: "host", status: "awaitingInput", startedAt: start - 60_000, updatedAt: start + 1
        }));
        expect(httpStale.status).toBe(200);
        expect(await httpStale.json()).toEqual({ ok: true, stale: true });

        // Advancing updatedAt with the same status hits duplicate via WS.
        expect(await wsNotify("e5", "event", {
          chatId: "live", deviceId: "host", status: "awaitingInput", startedAt: start - 60_000, updatedAt: start + 2
        })).toEqual({ t: "notified", id: "e5", status: 200, body: { ok: true, duplicate: true } });

        // Bystander socket received NO `notified` frames (only `rows` broadcasts from seed).
        const bystanderExtra = parseFrames(bystander.frames.slice(bystanderBaseline));
        expect(bystanderExtra.filter(f => f.t === "notified")).toEqual([]);
      } finally {
        clock.mockRestore();
        await state.storage.deleteAlarm();
      }
    });
  });

  it("matches HTTP activity behavior: clears pending events and returns readEventIds + badge", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("notify-ws-activity")), async (_, state) => {
      const start = Date.now();
      const clock = vi.spyOn(Date, "now").mockReturnValue(start);
      const room = new RegistryRoom(state, ENV);
      const phone = peer("phone");
      try {
        await room.webSocketMessage(phone.ws, JSON.stringify({
          t: "hello", cursor: null, device: "phone", caps: ["notify"]
        }));
        seedRecipient(state.storage.sql, start);
        await seedSpace(room, 1, "space-a");
        await seedChat(room, 2, "chat-1", { id: "chat-1", deviceId: "host", spaceId: "space-a" });

        // Enqueue a pending alert via WS event.
        await room.webSocketMessage(phone.ws, JSON.stringify({
          t: "notify", id: "ev-1", path: "event",
          body: { chatId: "chat-1", deviceId: "host", status: "working", startedAt: start - 60_000, updatedAt: start }
        }));
        await room.webSocketMessage(phone.ws, JSON.stringify({
          t: "notify", id: "ev-2", path: "event",
          body: { chatId: "chat-1", deviceId: "host", status: "awaitingInput", startedAt: start - 60_000, updatedAt: start + 1 }
        }));
        const pendingIds = [...state.storage.sql.exec("SELECT id FROM notify_events")].map(r => r.id);
        expect(pendingIds).toHaveLength(1);

        // iOS views the chat via WS notify activity -> retires event & clears unread badge.
        const before = phone.frames.length;
        await room.webSocketMessage(phone.ws, JSON.stringify({
          t: "notify", id: "act-1", path: "activity",
          body: {
            clientId: "phone", platform: "ios", foreground: true,
            sequence: 1, interactionAgeMs: 0, chatId: "chat-1"
          }
        }));
        const reply = JSON.parse(phone.frames[before]!) as Record<string, unknown>;
        expect(reply).toEqual({
          t: "notified",
          id: "act-1",
          status: 200,
          body: {
            ok: true,
            available: true,
            scope: state.id.toString(),
            readEventIds: pendingIds,
            badgeCount: 0,
            badgeRevision: 2
          }
        });
        expect([...state.storage.sql.exec("SELECT id FROM notify_events")]).toEqual([]);

        // Stale sequence returns readEventIds: [] without modifying state.
        const beforeStale = phone.frames.length;
        await room.webSocketMessage(phone.ws, JSON.stringify({
          t: "notify", id: "act-2", path: "activity",
          body: {
            clientId: "phone", platform: "ios", foreground: true,
            sequence: 1, interactionAgeMs: 0, chatId: null
          }
        }));
        expect(JSON.parse(phone.frames[beforeStale]!)).toEqual({
          t: "notified",
          id: "act-2",
          status: 200,
          body: {
            ok: true,
            available: true,
            scope: state.id.toString(),
            readEventIds: [],
            badgeCount: 0,
            badgeRevision: 2
          }
        });
      } finally {
        clock.mockRestore();
        await state.storage.deleteAlarm();
      }
    });
  });

  it("returns 400 invalid_request for bad bodies and bad_frame for bad envelopes without closing the socket", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("notify-ws-invalid")), async (_, state) => {
      const room = new RegistryRoom(state, ENV);
      let closed = false;
      const p = peer("dev");
      p.ws.close = () => { closed = true; };

      await room.webSocketMessage(p.ws, JSON.stringify({
        t: "hello", cursor: null, device: "dev", caps: ["notify"]
      }));

      // Invalid envelope fields (id / path) -> bad_frame error.
      for (const frame of [
        { t: "notify", id: "", path: "event", body: {} },
        { t: "notify", id: "x".repeat(129), path: "event", body: {} },
        { t: "notify", id: 42, path: "event", body: {} },
        { t: "notify", id: "ok", path: "register", body: {} },
        { t: "notify", id: "ok", path: "settings", body: {} }
      ]) {
        const idx = p.frames.length;
        await room.webSocketMessage(p.ws, JSON.stringify(frame));
        expect(JSON.parse(p.frames[idx]!)).toMatchObject({ t: "error", code: "bad_frame" });
      }

      // Invalid bodies -> { t: "notified", id, status: 400, body: { error: "invalid_request" } }.
      for (const [i, badBody] of [
        null,
        [],
        "not-an-object",
        { chatId: "../bad", deviceId: "host", status: "working", updatedAt: Date.now() },
        { clientId: "x", platform: "toaster", foreground: true, sequence: 1, interactionAgeMs: 0, chatId: null },
        { pad: "x".repeat(17_000) }
      ].entries()) {
        const id = `bad-${i}`;
        const path = i === 4 ? "activity" : "event";
        const idx = p.frames.length;
        await room.webSocketMessage(p.ws, JSON.stringify({ t: "notify", id, path, body: badBody }));
        expect(JSON.parse(p.frames[idx]!)).toEqual({
          t: "notified",
          id,
          status: 400,
          body: { error: "invalid_request" }
        });
      }

      // Socket was never closed and still answers probes normally.
      expect(closed).toBe(false);
      const probeIdx = p.frames.length;
      await room.webSocketMessage(p.ws, JSON.stringify({ t: "probe" }));
      expect(JSON.parse(p.frames[probeIdx]!)).toMatchObject({ t: "probe-ok" });
    });
  });

  it("works end-to-end over a real RegistryRoom WebSocket upgrade", async () => {
    const stub = env.REGISTRY_ROOMS.get(env.REGISTRY_ROOMS.idFromName("reg1/org-n2/user-n2"));
    const join = async (device: string, caps: string[]) => {
      const response = await stub.fetch(`https://registry/ws?org=org-n2&device=${device}`, {
        headers: { Upgrade: "websocket", [AUTH_USER_HEADER]: "user-n2" }
      });
      expect(response.status).toBe(101);
      const ws = response.webSocket!;
      const frames: Record<string, unknown>[] = [];
      let closed = false;
      ws.addEventListener("message", event => {
        frames.push(JSON.parse(event.data as string) as Record<string, unknown>);
        bump();
      });
      ws.addEventListener("close", () => {
        closed = true;
        bump();
      });
      ws.accept();
      ws.send(JSON.stringify({ t: "hello", cursor: null, device, caps }));
      await until(() => frames.some(f => f.t === "state"));
      return { ws, frames, isClosed: () => closed };
    };

    const capable = await join("mac-n2", ["notify"]);
    const legacy = await join("old-n2", ["trust"]);
    try {
      expect(capable.frames.find(f => f.t === "state")?.notify).toBe(true);
      expect(legacy.frames.find(f => f.t === "state")).not.toHaveProperty("notify");

      // Legacy socket gets bad_frame on notify.
      legacy.ws.send(JSON.stringify({
        t: "notify", id: "leg-1", path: "activity",
        body: { clientId: "old-n2", platform: "desktop", foreground: true, sequence: 1, interactionAgeMs: 0, chatId: null }
      }));
      await until(() => legacy.frames.some(f => f.t === "error" && f.code === "bad_frame"));

      // Capable socket sends valid event + invalid body without disconnect.
      capable.ws.send(JSON.stringify({
        t: "notify", id: "cap-1", path: "event",
        body: { chatId: "missing-chat", deviceId: "mac-n2", status: "working", updatedAt: Date.now() }
      }));
      await until(() => capable.frames.some(f => f.t === "notified" && f.id === "cap-1"));
      expect(capable.frames.find(f => f.t === "notified" && f.id === "cap-1")).toEqual({
        t: "notified", id: "cap-1", status: 200, body: { ok: true, ignored: true, reason: "chat" }
      });

      capable.ws.send(JSON.stringify({ t: "notify", id: "cap-bad", path: "event", body: null }));
      await until(() => capable.frames.some(f => f.t === "notified" && f.id === "cap-bad"));
      expect(capable.frames.find(f => f.t === "notified" && f.id === "cap-bad")).toEqual({
        t: "notified", id: "cap-bad", status: 400, body: { error: "invalid_request" }
      });

      // Legacy socket never received any notified frame, and capable socket stayed open.
      expect(legacy.frames.filter(f => f.t === "notified")).toEqual([]);
      expect(capable.isClosed()).toBe(false);
    } finally {
      capable.ws.close(1000, "done");
      legacy.ws.close(1000, "done");
    }
  });
});
