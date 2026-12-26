/**
 * Push notifications of an encrypted chat (docs/design/e2e-chats.md §7).
 *
 * Why it matters: alert text is generic for every chat, but the host's
 * session event used to be able to carry a goal's objective and reason in
 * `asking`, and the Worker keeps that event. For an encrypted chat nothing
 * of the owner's text may stay on the Edge.
 *
 * What must stay true: from whatever `asking` the host sends, the Worker
 * stores only its stand-in (`requestId`, `fromChatId`); the push carries the
 * notice kind and ids, its text is "Your input is needed" / "Open Cypher to
 * view the session." and nothing else; a sealed chat row (stand-in title, `titleSealed`, `e2e`) notifies
 * like any other.
 */
import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it, vi } from "vitest";
import { Notifications } from "../../src/notifications/notifications";
import { formatApnsAlert, noticeText } from "../../src/notifications/notifications-model";
import type { Row } from "../../src/registry/registry-core";
import { recordingPushEnv, row } from "./support";

const CANARY = "CANARY-objective-7f3a";
const CANARY_REASON = "CANARY-reason-9b1c";
const CANARY_ASKED_BY = "CANARY-agent-4d2e";
const CANARY_BOT_NAME = "CANARY-workspace-sealed-name";

describe("encrypted chat notifications", () => {
  it("stores only the asking stand-in and sends semantic labels without leaking encrypted fields", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("e2e-notify")), async (_instance, state) => {
      const rows = new Map<string, Row>();
      rows.set("spaces/project", row("spaces", "project", {}));
      rows.set("chats/enc", row("chats", "enc", {
        deviceId: "host", spaceId: "project", title: "加密聊天", titleSealed: "e2e1:AAAA",
        e2e: { v: 1, state: "on", keys: [{ id: "8c1f0a77d2e94b30", ak: 1, wrap: "x" }], since: 1 }
      }));
      const sent: { message: Record<string, unknown> }[] = [];
      const service = new Notifications(state, recordingPushEnv(sent), (kind, id) => rows.get(`${kind}/${id}`), () => {});
      state.storage.sql.exec("INSERT INTO notify_kv(key,value) VALUES('recipients',?)",
        JSON.stringify([{ id: "b".repeat(64), lease: "lease", installationId: "phone", epoch: 1 }]));
      const now = Date.now();
      state.storage.sql.exec("INSERT INTO notify_kv(key,value) VALUES('target:enc',?)",
        JSON.stringify({ clientId: "phone", platform: "ios", at: now }));
      const event = (body: Record<string, unknown>) => service.fetch(new Request("https://test", {
        method: "POST",
        body: JSON.stringify({ chatId: "enc", deviceId: "host", startedAt: now - 1000, ...body })
      }), "event");
      expect((await event({ status: "working", updatedAt: now - 500 })).status).toBe(200);
      // A host that still sends the full ask (a goal with its objective/reason and askedBy).
      const response = await event({
        status: "awaitingInput", updatedAt: now,
        asking: {
          requestId: "req-1", askedAt: now, fromChatId: "enc",
          askedBy: CANARY_ASKED_BY,
          goal: { objective: CANARY, reason: CANARY_REASON }
        }
      });
      expect(response.status).toBe(200);
      expect(await response.json()).toEqual({ ok: true, queued: true });
      const clock = vi.spyOn(Date, "now").mockReturnValue(now + 5 * 60_000);
      try {
        await service.flush();
      } finally {
        clock.mockRestore();
      }
      const stored = [
        ...state.storage.sql.exec("SELECT key, value FROM notify_kv"),
        ...state.storage.sql.exec("SELECT id AS key, value FROM notify_events"),
        ...state.storage.sql.exec("SELECT chat_id AS key, value FROM notify_unread")
      ].map((raw) => `${String(raw.key)}=${String(raw.value)}`);
      expect(stored.some((line) => line.startsWith("eventState:enc="))).toBe(true);
      expect(JSON.parse(stored.find((line) => line.startsWith("eventState:enc="))!.slice("eventState:enc=".length)))
        .toMatchObject({ asking: { requestId: "req-1", fromChatId: "enc", isGoal: true } });
      for (const secret of [CANARY, CANARY_REASON, CANARY_ASKED_BY, "加密聊天"]) {
        expect(stored.join("\n")).not.toContain(secret);
        expect(JSON.stringify(sent)).not.toContain(secret);
      }
      expect(sent).toHaveLength(1);
      expect(sent[0]).toMatchObject({
        message: { kind: "input", eventKind: "goal_blocked", sourceKind: "session", chatId: "enc" }
      });
      expect(sent[0]?.message.projectName).toBeUndefined();
      expect(noticeText("input")).toEqual({ title: "Your input is needed", body: "Open Cypher to view the session." });
    });
  });

  it("includes sanitized spaces.name for E2E project sessions, preserves permission/tone enums, and never leaks sealed workspace names", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("e2e-notify-phase1")), async (_instance, state) => {
      const rows = new Map<string, Row>();
      rows.set("spaces/project", row("spaces", "project", { name: "  cypher\n\tapp\u0007  " }));
      rows.set("chats/enc", row("chats", "enc", {
        deviceId: "host", spaceId: "project", title: "加密聊天", titleSealed: "e2e1:AAAA",
        e2e: { v: 1, state: "on", keys: [{ id: "8c1f0a77d2e94b30", ak: 1, wrap: "x" }], since: 1 }
      }));
      rows.set("bots/ws", row("bots", "ws", {
        id: "ws", chatId: "wschat", hostDeviceId: "host",
        name: CANARY_BOT_NAME, nameSealed: "e2e1:BBBB"
      }));
      rows.set("chats/wschat", row("chats", "wschat", {
        id: "wschat", deviceId: "host", bot: { botId: "ws", origin: "owner" },
        title: "加密工作区", titleSealed: "e2e1:CCCC"
      }));
      const sent: { message: Record<string, unknown> }[] = [];
      const service = new Notifications(state, recordingPushEnv(sent), (kind, id) => rows.get(`${kind}/${id}`), () => {});
      state.storage.sql.exec("INSERT INTO notify_kv(key,value) VALUES('recipients',?)",
        JSON.stringify([{ id: "b".repeat(64), lease: "lease", installationId: "phone", epoch: 1 }]));
      const now = Date.now();
      state.storage.sql.exec("INSERT INTO notify_kv(key,value) VALUES('target:enc',?)",
        JSON.stringify({ clientId: "phone", platform: "ios", at: now }));

      const postEvent = (body: Record<string, unknown>) => service.fetch(new Request("https://test", {
        method: "POST",
        body: JSON.stringify({ deviceId: "host", startedAt: now - 1000, ...body })
      }), "event");

      // 1. E2E project session with mirrored subagent high-risk permission stand-in + canary fields.
      expect((await postEvent({ chatId: "enc", status: "working", updatedAt: now - 500 })).status).toBe(200);
      expect((await postEvent({
        chatId: "enc", status: "awaitingInput", updatedAt: now,
        asking: {
          requestId: "req-perm", askedAt: now, fromChatId: "sub-1",
          permission: "escalate", tone: "warning",
          askedBy: CANARY_ASKED_BY,
          goal: { objective: CANARY, reason: CANARY_REASON }
        }
      })).status).toBe(200);

      // 2. E2E workspace chat with goal: prefix stand-in (no goal object, sealed workspace name).
      expect((await postEvent({ chatId: "wschat", status: "working", updatedAt: now - 500 })).status).toBe(200);
      expect((await postEvent({
        chatId: "wschat", status: "awaitingInput", updatedAt: now,
        asking: { requestId: "goal:g-42", askedAt: now, askedBy: CANARY_ASKED_BY }
      })).status).toBe(200);

      const clock = vi.spyOn(Date, "now").mockReturnValue(now + 12_000);
      try {
        await service.flush();
      } finally {
        clock.mockRestore();
      }

      const dump = [
        ...state.storage.sql.exec("SELECT key, value FROM notify_kv"),
        ...state.storage.sql.exec("SELECT id AS key, value FROM notify_events"),
        ...state.storage.sql.exec("SELECT chat_id AS key, value FROM notify_unread")
      ].map((raw) => `${String(raw.key)}=${String(raw.value)}`).join("\n");

      for (const secret of [CANARY, CANARY_REASON, CANARY_ASKED_BY, CANARY_BOT_NAME, "加密聊天", "加密工作区"]) {
        expect(dump).not.toContain(secret);
        expect(JSON.stringify(sent)).not.toContain(secret);
      }

      expect(sent).toHaveLength(2);
      const projMsg = sent.find(s => s.message.chatId === "enc")!.message;
      const wsMsg = sent.find(s => s.message.chatId === "wschat")!.message;

      expect(projMsg).toMatchObject({
        kind: "input",
        eventKind: "permission_warning",
        sourceKind: "subagent",
        projectName: "cypher app",
        chatId: "enc",
        projectId: "project"
      });
      expect(formatApnsAlert("input", "permission_warning", "subagent", false, projMsg.projectName as string)).toEqual({
        title: "cypher app · High-risk approval needed",
        body: "A subagent is waiting for your approval.",
        projectName: "cypher app"
      });

      expect(wsMsg).toMatchObject({
        kind: "input",
        eventKind: "goal_blocked",
        sourceKind: "topic",
        chatId: "wschat",
        projectId: "ws",
        workspaceId: "ws"
      });
      expect(wsMsg.projectName).toBeUndefined();
      expect(formatApnsAlert("input", "goal_blocked", "topic", true, undefined)).toEqual({
        title: "Goal blocked",
        body: "A workspace goal needs your help to continue.",
        projectName: null
      });
    });
  });
});
