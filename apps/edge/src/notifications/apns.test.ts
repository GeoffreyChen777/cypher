import { afterEach, describe, expect, it, vi } from "vitest";
import { exportPKCS8, generateKeyPair } from "jose";
import { APNS_TOPIC, notificationsAvailable, sendAPNs } from "./apns";
import type { Env } from "../env";
afterEach(() => { vi.unstubAllGlobals(); vi.restoreAllMocks(); });
async function configured(): Promise<Env> {
  const key = await generateKeyPair("ES256", { extractable: true });
  return { NOTIFICATIONS_ENABLED: "true", APNS_TEAM_ID: "TEAM123456", APNS_KEY_ID: "TESTKEY001",
    APNS_PRIVATE_KEY: await exportPKCS8(key.privateKey), PUSH_DEVICES: {} } as Env;
}
const message = () => ({ id: crypto.randomUUID(), scope: "a".repeat(64),
  chatId: "chat", projectId: "project", kind: "completed" as const, expires: Date.now() + 60_000 });
describe("APNs transport", () => {
  it("diagnoses provider-key failure without disclosing key material", async () => {
    const log = vi.spyOn(console, "warn").mockImplementation(() => {});
    const fetcher = vi.fn(); vi.stubGlobal("fetch", fetcher);
    const env = await configured();
    env.APNS_PRIVATE_KEY = "invalid-sensitive-private-key";
    expect(await sendAPNs(env, "0".repeat(64), "production", message())).toBe("retry");
    expect(fetcher).not.toHaveBeenCalled();
    expect(log).toHaveBeenCalledWith("apns_delivery", JSON.stringify({ stage: "provider_token_failed", error: "TypeError" }));
    expect(JSON.stringify(log.mock.calls)).not.toContain(env.APNS_PRIVATE_KEY);
  });
  it("logs only allowlisted APNs reasons and never raw exceptions or bodies", async () => {
    const log = vi.spyOn(console, "warn").mockImplementation(() => {});
    const env = await configured();
    vi.stubGlobal("fetch", async () => Response.json({ reason: "InvalidProviderToken", token: "sensitive" }, { status: 403 }));
    await sendAPNs(env, "0".repeat(64), "production", message());
    expect(log).toHaveBeenLastCalledWith("apns_delivery",
      JSON.stringify({ stage: "rejected", status: 403, reason: "InvalidProviderToken" }));
    vi.stubGlobal("fetch", async () => Response.json({ reason: "sensitive-response" }, { status: 500 }));
    await sendAPNs(env, "0".repeat(64), "production", message());
    expect(log).toHaveBeenLastCalledWith("apns_delivery",
      JSON.stringify({ stage: "rejected", status: 500, reason: "Other" }));
    vi.stubGlobal("fetch", async () => { throw new Error("sensitive-url"); });
    await sendAPNs(env, "0".repeat(64), "production", message());
    expect(log).toHaveBeenLastCalledWith("apns_delivery", JSON.stringify({ stage: "transport_failed", error: "Error" }));
    expect(JSON.stringify(log.mock.calls)).not.toContain("sensitive");
  });
  it("is disabled unless explicitly configured", async () => {
    const fetcher = vi.fn(); vi.stubGlobal("fetch", fetcher);
    expect(notificationsAvailable({} as Env)).toBe(false);
    expect(await sendAPNs({} as Env, "0".repeat(64), "production", message())).toBe("retry");
    expect(fetcher).not.toHaveBeenCalled();
  });
  it("uses the correct Apple environment and only generic lock-screen text", async () => {
    const requests: { url: string; options: RequestInit }[] = [];
    vi.stubGlobal("fetch", async (url: string, options: RequestInit) => {
      requests.push({ url, options }); return new Response(null, { status: 200 });
    });
    const env = await configured();
    expect(await sendAPNs(env, "0".repeat(64), "production", message())).toBe("sent");
    expect(await sendAPNs(env, "0".repeat(64), "development", message())).toBe("sent");
    const [production, sandbox] = requests;
    expect(production?.url).toMatch(/^https:\/\/api\.push\.apple\.com\//);
    expect(sandbox?.url).toMatch(/^https:\/\/api\.sandbox\.push\.apple\.com\//);
    const headers = new Headers(production?.options.headers);
    expect(headers.get("apns-topic")).toBe(APNS_TOPIC);
    expect(headers.get("authorization")?.startsWith("bearer ")).toBe(true);
    const body = JSON.parse(production?.options.body as string);
    expect(body.aps.alert).toEqual({ title: "Task completed", body: "Open Cypher to view the session." });
    expect(Object.keys(body.cypher).sort()).toEqual(["chatId", "eventId", "kind", "projectId", "scope", "version"]);
    expect(headers.get("authorization") === new Headers(sandbox?.options.headers).get("authorization")).toBe(true);
  });
  it("invalidates bad device tokens and retries transient/provider failures", async () => {
    const env = await configured();
    for (const [status, reason, expected] of [
      [410, "Unregistered", "invalid"], [400, "BadDeviceToken", "invalid"],
      [429, "TooManyRequests", "retry"], [503, "ServiceUnavailable", "retry"],
      [403, "InvalidProviderToken", "retry"]
    ] as const) {
      vi.stubGlobal("fetch", async () => Response.json({ reason }, { status }));
      expect(await sendAPNs(env, "0".repeat(64), "production", message())).toBe(expected);
    }
  });
  it("sends absolute badges on alerts and badge-only zero without alert or sound", async () => {
    const requests: RequestInit[] = [];
    vi.stubGlobal("fetch", async (_: string, options: RequestInit) => {
      requests.push(options); return new Response(null, { status: 200 });
    });
    const env = await configured();
    await sendAPNs(env, "0".repeat(64), "production", { ...message(), badgeCount: 3, badgeRevision: 7 });
    await sendAPNs(env, "0".repeat(64), "production", {
      id: crypto.randomUUID(), scope: "a".repeat(64), kind: "badge", expires: Date.now() + 60_000,
      badgeCount: 0, badgeRevision: 8
    });
    const alert = JSON.parse(requests[0]?.body as string), badge = JSON.parse(requests[1]?.body as string);
    expect(alert.aps.badge).toBe(3);
    expect(badge.aps).toEqual({ badge: 0 });
    expect(badge.cypher).toMatchObject({ kind: "badge", badgeCount: 0, badgeRevision: 8 });
    expect(badge.cypher.chatId).toBeUndefined();
    expect(new Headers(requests[1]?.headers).get("apns-push-type")).toBe("alert");
    expect(new Headers(requests[1]?.headers).get("apns-priority")).toBe("5");
  });
  it("names a workspace notice's workspace and Needs you item, and only those", async () => {
    const requests: RequestInit[] = [];
    vi.stubGlobal("fetch", async (_: string, options: RequestInit) => {
      requests.push(options); return new Response(null, { status: 200 });
    });
    const env = await configured();
    await sendAPNs(env, "0".repeat(64), "production", { ...message(), chatId: "wschat", projectId: "ws",
      kind: "input", workspaceId: "ws", itemKind: "plan", itemId: "w1" });
    await sendAPNs(env, "0".repeat(64), "production", { ...message(), chatId: "wschat", projectId: "ws",
      kind: "completed", workspaceId: "ws" });
    const [item, own] = requests.map(r => JSON.parse(r.body as string));
    expect(item.aps.alert).toEqual({ title: "Your input is needed", body: "Open Cypher to view the workspace." });
    expect(item.cypher).toMatchObject({ kind: "input", chatId: "wschat", projectId: "ws",
      workspaceId: "ws", itemKind: "plan", itemId: "w1" });
    expect(Object.keys(own.cypher).sort())
      .toEqual(["chatId", "eventId", "kind", "projectId", "scope", "version", "workspaceId"]);
  });
  it("formats Phase 1 semantic copy, sanitized projectName, and routine itemKind while omitting workspace names", async () => {
    const requests: RequestInit[] = [];
    vi.stubGlobal("fetch", async (_: string, options: RequestInit) => {
      requests.push(options); return new Response(null, { status: 200 });
    });
    const env = await configured();
    await sendAPNs(env, "0".repeat(64), "production", {
      ...message(),
      kind: "input",
      eventKind: "permission_warning",
      sourceKind: "session",
      projectName: "  cypher\n\tapp\u0007  "
    });
    await sendAPNs(env, "0".repeat(64), "production", {
      ...message(),
      chatId: "topic-2",
      projectId: "ws",
      workspaceId: "ws",
      kind: "completed",
      eventKind: "reminder",
      sourceKind: "routine",
      itemKind: "routine",
      itemId: "r1",
      projectName: "Sealed Workspace Name"
    });
    await sendAPNs(env, "0".repeat(64), "production", {
      ...message(),
      chatId: "topic-2",
      projectId: "ws",
      workspaceId: "ws",
      kind: "completed",
      eventKind: "plan_completed",
      sourceKind: "plan",
      itemKind: "plan",
      itemId: "w1"
    });
    const [perm, reminder, plan] = requests.map(r => JSON.parse(r.body as string));
    expect(perm.aps.alert).toEqual({
      title: "cypher app · High-risk approval needed",
      body: "A session is waiting for your approval."
    });
    expect(perm.cypher).toMatchObject({
      version: 1,
      kind: "input",
      eventKind: "permission_warning",
      sourceKind: "session",
      projectName: "cypher app"
    });
    expect(reminder.aps.alert).toEqual({
      title: "Reminder",
      body: "Open Cypher to view your reminder."
    });
    expect(reminder.cypher).toMatchObject({
      version: 1,
      kind: "completed",
      eventKind: "reminder",
      sourceKind: "routine",
      chatId: "topic-2",
      projectId: "ws",
      workspaceId: "ws",
      itemKind: "routine",
      itemId: "r1"
    });
    expect(reminder.cypher.projectName).toBeUndefined();
    expect(JSON.stringify(reminder)).not.toContain("Sealed Workspace Name");
    expect(plan.aps.alert).toEqual({
      title: "Plan completed",
      body: "Open Cypher to view the plan."
    });
    expect(plan.cypher).toMatchObject({
      version: 1,
      kind: "completed",
      eventKind: "plan_completed",
      sourceKind: "plan",
      itemKind: "plan",
      itemId: "w1"
    });
  });
  it("rejects malformed badge counts before contacting Apple", async () => {
    const fetcher = vi.fn(); vi.stubGlobal("fetch", fetcher);
    const env = await configured();
    for (const badgeCount of [-1, 1.5, Number.MAX_SAFE_INTEGER]) {
      expect(await sendAPNs(env, "0".repeat(64), "production",
        { ...message(), badgeCount, badgeRevision: 1 })).toBe("retry");
    }
    expect(fetcher).not.toHaveBeenCalled();
  });
});
