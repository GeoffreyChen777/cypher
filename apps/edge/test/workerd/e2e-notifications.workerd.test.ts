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
import { noticeText } from "../../src/notifications/notifications-model";
import type { Row } from "../../src/registry/registry-core";
import { recordingPushEnv, row } from "./support";

const CANARY = "CANARY-objective-7f3a";

describe("encrypted chat notifications", () => {
  it("stores only the asking stand-in and sends generic text", async () => {
    await runInDurableObject(env.TEST_LOG.get(env.TEST_LOG.idFromName("e2e-notify")), async (_instance, state) => {
      const rows = new Map<string, Row>();
      rows.set("spaces/project", row("spaces", "project", {}));
      rows.set("chats/enc", row("chats", "enc", {
        deviceId: "host", spaceId: "project", title: "加密聊天", titleSealed: "e2e1:AAAA",
        e2e: { v: 1, state: "on", keys: [{ id: "8c1f0a77d2e94b30", ak: 1, wrap: "x" }], since: 1 }
      }));
      const sent: unknown[] = [];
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
      // A host that still sends the full ask (a goal with its objective).
      const response = await event({
        status: "awaitingInput", updatedAt: now,
        asking: { requestId: "req-1", askedAt: now, fromChatId: "enc", goal: { objective: CANARY, reason: CANARY } }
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
        ...state.storage.sql.exec("SELECT id AS key, value FROM notify_events")
      ].map((raw) => `${String(raw.key)}=${String(raw.value)}`);
      expect(stored.some((line) => line.startsWith("eventState:enc="))).toBe(true);
      expect(JSON.parse(stored.find((line) => line.startsWith("eventState:enc="))!.slice("eventState:enc=".length)))
        .toMatchObject({ asking: { requestId: "req-1", fromChatId: "enc" } });
      expect(stored.join("\n")).not.toContain(CANARY);
      expect(JSON.stringify(sent)).not.toContain(CANARY);
      expect(JSON.stringify(sent)).not.toContain("加密聊天");
      expect(sent).toHaveLength(1);
      // The alert text is built from the kind alone (noticeText).
      expect(sent[0]).toMatchObject({ message: { kind: "input", chatId: "enc" } });
      expect(noticeText("input")).toEqual({ title: "Your input is needed", body: "Open Cypher to view the session." });
    });
  });
});
