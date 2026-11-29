import { describe, expect, it, vi } from "vitest";
vi.mock("./notifications/apns-sender", () => ({ APNsSender: class {} }));
vi.mock("./install.sh", () => ({ default: "" }));
import worker from "./index";
import type { Env } from "./env";
import { AUTH_USER_HEADER } from "./env";

describe("notification route boundaries", () => {
  it("authenticates and isolates settings/activity/register by both organization and user", async () => {
    const names: string[] = [], requests: Request[] = [];
    const env = { AUTH_MODE: "dev", REGISTRY_ROOMS: {
      idFromName(name: string) { names.push(name); return name; },
      get() { return { fetch(request: Request) { requests.push(request); return Response.json({ ok: true }); } }; }
    } } as unknown as Env;
    const call = (token?: string, org = "org") => worker.fetch(new Request(
      `https://edge.test/registry/${org}/notifications/settings`, { headers: {
        ...(token ? { Authorization: `Bearer ${token}` } : {}), [AUTH_USER_HEADER]: "victim"
      } }), env);
    expect((await call()).status).toBe(401);
    expect((await call("alice@other")).status).toBe(403);
    expect(names).toHaveLength(0);
    expect((await call("alice@org")).status).toBe(200);
    expect((await call("bob@org")).status).toBe(200);
    expect(names).toEqual(["reg1/org/alice", "reg1/org/bob"]);
    expect(requests.map(r => r.headers.get(AUTH_USER_HEADER))).toEqual(["alice", "bob"]);
    expect(requests[0]?.url).toBe("https://edge.test/notifications/settings");
  });
  it("the unauthenticated capability can only request revocation, never registration or sending", async () => {
    const requests: Request[] = [];
    const env = { PUSH_DEVICES: {
      idFromString: (id: string) => id,
      get: () => ({ fetch(request: Request) { requests.push(request); return Response.json({ permanent: true }); } })
    } } as unknown as Env;
    const post = (body: object) => worker.fetch(new Request("https://edge.test/notifications/revoke", {
      method: "POST", body: JSON.stringify(body)
    }), env);
    expect((await post({ bindingId: "a".repeat(64) })).status).toBe(400);
    expect(requests).toHaveLength(0);
    expect((await post({ bindingId: "a".repeat(64), scope: "b".repeat(64),
      lease: crypto.randomUUID(), epoch: 2, path: "/send", token: "forged" })).status).toBe(200);
    const [revoke] = requests;
    expect(revoke?.url).toBe("https://push/unregister");
    const forwarded = await revoke?.json() as object;
    expect(Object.keys(forwarded).sort()).toEqual(["epoch", "lease", "scope"]);
  });
});

interface Forwarded {
  ns: string;
  room: string;
  method: string;
  path: string;
  search: string;
  user: string | null;
}

/** An env whose DO namespaces record every forward and whose buckets hold
 * one object each (`blob/alice/c1/m1#c1`, `stable/latest.txt`). */
const routingEnv = () => {
  const forwarded: Forwarded[] = [];
  const blobReads: string[] = [];
  const namespace = (ns: string) => ({
    idFromName: (name: string) => name,
    get: (room: string) => ({
      fetch(request: Request) {
        const url = new URL(request.url);
        forwarded.push({
          ns, room, method: request.method, path: url.pathname, search: url.search,
          user: request.headers.get(AUTH_USER_HEADER)
        });
        return Response.json({ ok: true });
      }
    })
  });
  const r2Object = (key: string) => ({
    key, size: 2, httpEtag: `"${key}"`, body: "ok",
    writeHttpMetadata(headers: Headers) { headers.set("content-type", "text/plain"); }
  });
  const env = {
    AUTH_MODE: "dev",
    CHAT_ROOMS: namespace("CHAT_ROOMS"),
    REGISTRY_ROOMS: namespace("REGISTRY_ROOMS"),
    DEVICE_ROOMS: namespace("DEVICE_ROOMS"),
    BOT_ROOMS: namespace("BOT_ROOMS"),
    TRUST_ROOMS: namespace("TRUST_ROOMS"),
    BLOBS: {
      get: async (key: string) => { blobReads.push(`get ${key}`); return key === "blob/alice/c1/m1#c1" ? r2Object(key) : null; },
      head: async (key: string) => { blobReads.push(`head ${key}`); return key === "blob/alice/c1/m1#c1" ? r2Object(key) : null; }
    },
    RELEASES: { get: async (key: string) => (key === "stable/latest.txt" ? r2Object(key) : null) }
  } as unknown as Env;
  return { env, forwarded, blobReads };
};

type Route = [method: string, path: string, token: string | undefined, upgrade: boolean,
  status: number, forward?: { ns: string; room: string; path: string; search: string | RegExp }];

// Golden table for the whole fetch chain: what each request answers and, when
// it reaches a Durable Object, which namespace, room, path and query it gets.
const ROUTES: Route[] = [
  ["GET", "/health", undefined, false, 200],
  ["GET", "/install.sh", undefined, false, 200],
  ["HEAD", "/install.sh", undefined, false, 200],
  ["POST", "/install.sh", undefined, false, 401],
  ["GET", "/releases/stable/latest.txt", undefined, false, 200],
  ["HEAD", "/releases/stable/latest.txt", undefined, false, 200],
  ["GET", "/releases/stable/missing.txt", undefined, false, 404],
  ["GET", "/releases/a..b", undefined, false, 400],
  ["POST", "/releases/stable/latest.txt", undefined, false, 401],
  ["POST", "/auth/exchange", undefined, false, 501],
  ["GET", "/nope", undefined, false, 401],
  ["GET", "/nope", "alice", false, 404],
  ["GET", "/chat2/c1/stats", undefined, false, 401],

  ["GET", "/chat2/c1/ws?device=dev-1", "alice", false, 426],
  ["GET", "/chat2/c1/ws?device=dev-1", "alice", true, 200,
    { ns: "CHAT_ROOMS", room: "chat2/c1", path: "/ws", search: "?chatId=c1&device=dev-1" }],
  ["GET", "/chat2/c1/ws?device=bad!", "alice", true, 200,
    { ns: "CHAT_ROOMS", room: "chat2/c1", path: "/ws", search: "?chatId=c1" }],
  ["GET", "/chat2/c1/ws/extra", "alice", true, 404],
  ["GET", "/chat2/c1/checkpoint?x=1", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "chat2/c1", path: "/checkpoint", search: "?x=1" }],
  ["POST", "/chat2/c1/checkpoint?seqCovered=4", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "chat2/c1", path: "/checkpoint", search: "?seqCovered=4" }],
  ["GET", "/chat2/c1/rows?after=2", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "chat2/c1", path: "/rows", search: "?after=2" }],
  ["POST", "/chat2/c1/rows", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "chat2/c1", path: "/rows", search: "" }],
  ["GET", "/chat2/c1/tail", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "chat2/c1", path: "/tail", search: "" }],
  ["PUT", "/chat2/c1/tail", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "chat2/c1", path: "/tail", search: "" }],
  ["GET", "/chat2/c1/diff", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "chat2/c1", path: "/diff", search: "" }],
  ["PUT", "/chat2/c1/diff", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "chat2/c1", path: "/diff", search: "" }],
  ["GET", "/chat2/c1/stats", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "chat2/c1", path: "/stats", search: "" }],
  ["POST", "/chat2/c1/reset", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "chat2/c1", path: "/reset", search: "" }],
  ["GET", "/chat2/c1/reset", "alice", false, 404],
  ["POST", "/chat2/c1/stats", "alice", false, 404],
  ["GET", "/chat2/c1/unknown", "alice", false, 404],
  // The deleted-chat wipe is Worker-internal (chat/chat-wipe.ts): never forwarded.
  ["POST", "/chat2/c1/internal/wipe", "alice", false, 404],
  ["POST", "/chat2/c1/internal", "alice", false, 404],
  // The orphan sweep's probe is Worker-internal too (ops/orphan-sweep.ts).
  ["GET", "/chat2/c1/internal/probe", "alice", false, 404],
  ["GET", "/chat2/c1/stats/extra", "alice", false, 404],
  ["GET", "/chat2/c1", "alice", false, 404],
  ["GET", "/chat2/bad!id/stats", "alice", false, 404],
  // The route alone sets the room's mode: a client's own `mode` is dropped.
  ["GET", "/chat2/c1/rows?after=2&mode=e2e1", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "chat2/c1", path: "/rows", search: "?after=2" }],
  // docs/design/e2e-chats.md §5.2: the stub of an encrypted chat.
  ["POST", "/chat2/c1/stub?chatId=c2", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "chat2/c1", path: "/stub", search: "?chatId=c1" }],
  ["GET", "/chat2/c1/stub", "alice", false, 404],
  ["POST", "/chat2/c1/stub", undefined, false, 401],

  // docs/design/e2e-chats.md §5.1: an encrypted chat's room, `mode=e2e1`.
  ["GET", "/e2e1/c1/stats", undefined, false, 401],
  ["GET", "/e2e1/c1/ws?device=dev-1", "alice", false, 426],
  ["GET", "/e2e1/c1/ws?device=dev-1&mode=chat2", "alice", true, 200,
    { ns: "CHAT_ROOMS", room: "e2e1/c1", path: "/ws", search: "?chatId=c1&device=dev-1&mode=e2e1" }],
  ["GET", "/e2e1/c1/checkpoint", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "e2e1/c1", path: "/checkpoint", search: "?mode=e2e1" }],
  ["POST", "/e2e1/c1/checkpoint?seqCovered=4&mode=chat2", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "e2e1/c1", path: "/checkpoint", search: "?seqCovered=4&mode=e2e1" }],
  ["GET", "/e2e1/c1/rows?after=2&excludeOwn=1&device=d", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "e2e1/c1", path: "/rows", search: "?after=2&excludeOwn=1&device=d&mode=e2e1" }],
  ["POST", "/e2e1/c1/rows?device=d&batchId=b-1", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "e2e1/c1", path: "/rows", search: "?device=d&batchId=b-1&mode=e2e1" }],
  ["GET", "/e2e1/c1/stats", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "e2e1/c1", path: "/stats", search: "?mode=e2e1" }],
  ["POST", "/e2e1/c1/reset", "alice", false, 200,
    { ns: "CHAT_ROOMS", room: "e2e1/c1", path: "/reset", search: "?mode=e2e1" }],
  // No sidecars, no stub, no internal paths.
  ["PUT", "/e2e1/c1/tail", "alice", false, 404],
  ["GET", "/e2e1/c1/diff", "alice", false, 404],
  ["POST", "/e2e1/c1/stub", "alice", false, 404],
  ["POST", "/e2e1/c1/internal/wipe", "alice", false, 404],
  ["GET", "/e2e1/c1/internal/probe", "alice", false, 404],
  ["GET", "/e2e1/c1", "alice", false, 404],
  ["GET", "/e2e1/bad!id/stats", "alice", false, 404],

  ["GET", "/registry/org/stats", "alice", false, 403],
  ["GET", "/registry/other/stats", "alice@org", false, 403],
  ["GET", "/registry/org/stats?x=1", "alice@org", false, 200,
    { ns: "REGISTRY_ROOMS", room: "reg1/org/alice", path: "/stats", search: "" }],
  ["GET", "/registry/org/stats/extra", "alice@org", false, 200,
    { ns: "REGISTRY_ROOMS", room: "reg1/org/alice", path: "/stats", search: "" }],
  ["POST", "/registry/org/stats", "alice@org", false, 404],
  ["GET", "/registry/org/ws", "alice@org", false, 426],
  ["GET", "/registry/org/ws?device=dev-1", "alice@org", true, 200,
    { ns: "REGISTRY_ROOMS", room: "reg1/org/alice", path: "/ws", search: "?org=org&device=dev-1" }],
  ["GET", "/registry/org/ws?device=bad!", "alice@org", true, 200,
    { ns: "REGISTRY_ROOMS", room: "reg1/org/alice", path: "/ws", search: "?org=org" }],
  ["GET", "/registry/org/ws/extra", "alice@org", true, 200,
    { ns: "REGISTRY_ROOMS", room: "reg1/org/alice", path: "/ws", search: "?org=org" }],
  // Room-to-room only (T1): no client route reaches /trust-head.
  ["POST", "/registry/org/trust-head", "alice@org", false, 404],
  // The orphan sweep's registry reads are Worker-internal: never routed.
  ["GET", "/registry/org/internal/chats", "alice@org", false, 404],
  ["POST", "/registry/org/internal/backfill", "alice@org", false, 404],
  ["GET", "/registry/org/rows?after=3", "alice@org", false, 200,
    { ns: "REGISTRY_ROOMS", room: "reg1/org/alice", path: "/rows", search: "?after=3" }],
  ["POST", "/registry/org/rows", "alice@org", false, 404],
  ["POST", "/registry/org/push?batch=1", "alice@org", false, 200,
    { ns: "REGISTRY_ROOMS", room: "reg1/org/alice", path: "/push", search: "?batch=1" }],
  ["GET", "/registry/org/push", "alice@org", false, 404],
  ["POST", "/registry/org/reset?x=1", "alice@org", false, 200,
    { ns: "REGISTRY_ROOMS", room: "reg1/org/alice", path: "/reset", search: "" }],
  ["GET", "/registry/org/reset", "alice@org", false, 404],
  ["GET", "/registry/org/notifications/settings?x=1", "alice@org", false, 200,
    { ns: "REGISTRY_ROOMS", room: "reg1/org/alice", path: "/notifications/settings", search: "" }],
  ["PUT", "/registry/org/notifications/settings", "alice@org", false, 200,
    { ns: "REGISTRY_ROOMS", room: "reg1/org/alice", path: "/notifications/settings", search: "" }],
  ["GET", "/registry/org/notifications/activity", "alice@org", false, 200,
    { ns: "REGISTRY_ROOMS", room: "reg1/org/alice", path: "/notifications/activity", search: "" }],
  ["POST", "/registry/org/notifications/event", "alice@org", false, 200,
    { ns: "REGISTRY_ROOMS", room: "reg1/org/alice", path: "/notifications/event", search: "" }],
  ["POST", "/registry/org/notifications/register", "alice@org", false, 200,
    { ns: "REGISTRY_ROOMS", room: "reg1/org/alice", path: "/notifications/register", search: "" }],
  ["POST", "/registry/org/notifications/unregister", "alice@org", false, 200,
    { ns: "REGISTRY_ROOMS", room: "reg1/org/alice", path: "/notifications/unregister", search: "" }],
  ["GET", "/registry/org/notifications/bogus", "alice@org", false, 404],
  ["GET", "/registry/org/notifications/settings/extra", "alice@org", false, 404],
  ["GET", "/registry/org", "alice@org", false, 404],
  ["GET", "/registry/bad!/stats", "alice@bad!", false, 404],

  ["GET", "/device/dev1/ws?role=host&connId=c1", "alice", false, 426],
  ["GET", "/device/dev1/ws?role=host&connId=c%201", "alice", true, 200,
    { ns: "DEVICE_ROOMS", room: "d2/dev1", path: "/ws", search: "?role=host&connId=c%201" }],
  ["GET", "/device/dev1/ws?role=admin&connId=c1", "alice", true, 200,
    { ns: "DEVICE_ROOMS", room: "d2/dev1", path: "/ws", search: "?role=client&connId=c1" }],
  ["GET", "/device/dev1/ws", "alice", true, 200,
    { ns: "DEVICE_ROOMS", room: "d2/dev1", path: "/ws", search: /^\?role=client&connId=[0-9a-f-]{36}$/ }],
  ["GET", "/device/dev1/ws/extra?connId=c1", "alice", true, 200,
    { ns: "DEVICE_ROOMS", room: "d2/dev1", path: "/ws", search: "?role=client&connId=c1" }],
  ["GET", "/device/dev1/sidecar/repos?x=1", "alice", false, 200,
    { ns: "DEVICE_ROOMS", room: "d2/dev1", path: "/sidecar/repos", search: "" }],
  ["POST", "/device/dev1/sidecar/repos", "alice", false, 200,
    { ns: "DEVICE_ROOMS", room: "d2/dev1", path: "/sidecar/repos", search: "" }],
  ["PUT", "/device/dev1/sidecar/repos/extra", "alice", false, 200,
    { ns: "DEVICE_ROOMS", room: "d2/dev1", path: "/sidecar/repos", search: "" }],
  ["GET", "/device/dev1/sidecar/Repos", "alice", false, 404],
  ["GET", "/device/dev1/sidecar", "alice", false, 404],
  ["GET", "/device/dev1/status", "alice", false, 200,
    { ns: "DEVICE_ROOMS", room: "d2/dev1", path: "/status", search: "" }],
  ["DELETE", "/device/dev1/status/extra", "alice", false, 200,
    { ns: "DEVICE_ROOMS", room: "d2/dev1", path: "/status", search: "" }],
  ["POST", "/device/dev1/nudge", "alice", false, 200,
    { ns: "DEVICE_ROOMS", room: "d2/dev1", path: "/nudge", search: "" }],
  ["GET", "/device/dev1/nudge", "alice", false, 404],
  ["GET", "/device/dev1", "alice", false, 404],
  ["GET", "/device/bad!/status", "alice", false, 404],

  ["POST", "/bots/r1/publish?x=1", "alice", false, 200,
    { ns: "BOT_ROOMS", room: "bot1/r1", path: "/publish", search: "?room=r1" }],
  ["GET", "/bots/r1/inbox", "alice", false, 200,
    { ns: "BOT_ROOMS", room: "bot1/r1", path: "/inbox", search: "?room=r1" }],
  ["POST", "/bots/r1/invites", "alice", false, 200,
    { ns: "BOT_ROOMS", room: "bot1/r1", path: "/invites", search: "?room=r1" }],
  ["DELETE", "/bots/r1/invites/inv-1", "alice", false, 200,
    { ns: "BOT_ROOMS", room: "bot1/r1", path: "/invites/inv-1", search: "?room=r1" }],
  ["POST", "/bots/r1/connect", "alice", false, 200,
    { ns: "BOT_ROOMS", room: "bot1/r1", path: "/connect", search: "?room=r1" }],
  ["DELETE", "/bots/r1/connections/cn-1", "alice", false, 200,
    { ns: "BOT_ROOMS", room: "bot1/r1", path: "/connections/cn-1", search: "?room=r1" }],
  ["POST", "/bots/r1/ask", "alice", false, 200,
    { ns: "BOT_ROOMS", room: "bot1/r1", path: "/ask", search: "?room=r1" }],
  ["POST", "/bots/r1/answer", "alice", false, 200,
    { ns: "BOT_ROOMS", room: "bot1/r1", path: "/answer", search: "?room=r1" }],
  ["POST", "/bots/r1/state", "alice", false, 200,
    { ns: "BOT_ROOMS", room: "bot1/r1", path: "/state", search: "?room=r1" }],
  ["POST", "/bots/r1/ack", "alice", false, 200,
    { ns: "BOT_ROOMS", room: "bot1/r1", path: "/ack", search: "?room=r1" }],
  // The rooms' DO-to-DO paths are never routed, whatever the method.
  ["POST", "/bots/r1/peer/ask", "alice", false, 404],
  ["POST", "/bots/r1/peer", "alice", false, 404],
  ["GET", "/bots/r1/publish", "alice", false, 404],
  ["DELETE", "/bots/r1/invites", "alice", false, 404],
  ["DELETE", "/bots/r1/connections/bad!", "alice", false, 404],
  ["POST", "/bots/r1/ask/extra", "alice", false, 404],
  ["GET", "/bots/r1", "alice", false, 404],
  ["GET", "/bots/bad!/inbox", "alice", false, 404],
  ["GET", "/bots/r1/inbox", undefined, false, 401],

  ["GET", "/blob/c1/m1%23c1", "alice", false, 200],
  ["HEAD", "/blob/c1/m1%23c1", "alice", false, 200],
  ["GET", "/blob/c1/missing", "alice", false, 404],
  ["GET", "/blob/c1/a%2Fb", "alice", false, 400],
  ["GET", "/blob/c1/%E0", "alice", false, 400],
  ["PUT", "/blob/c1/m1%23c1", "alice", false, 404],
  ["GET", "/blob/bad!/part", "alice", false, 404],
  ["GET", "/blob/c1/m1%23c1", undefined, false, 401],

  // The trust room is always the caller's own.
  ["GET", "/trust/chain", undefined, false, 401],
  ["GET", "/trust/chain?user=bob", "alice", false, 200,
    { ns: "TRUST_ROOMS", room: "t1/alice", path: "/chain", search: "" }],
  ["POST", "/trust/chain", "bob", false, 200,
    { ns: "TRUST_ROOMS", room: "t1/bob", path: "/chain", search: "" }],
  ["PUT", "/trust/pairing/0123456789abcdef0123456789abcdef/join", "alice", false, 200,
    { ns: "TRUST_ROOMS", room: "t1/alice", path: "/pairing/0123456789abcdef0123456789abcdef/join", search: "" }],
  // docs/design/e2e-chats.md §3.9: end-to-end key records.
  ["GET", "/trust/e2e?user=bob", "alice", false, 200,
    { ns: "TRUST_ROOMS", room: "t1/alice", path: "/e2e", search: "" }],
  ["POST", "/trust/e2e/keys", "alice", false, 200,
    { ns: "TRUST_ROOMS", room: "t1/alice", path: "/e2e/keys", search: "" }],
  ["PUT", "/trust/e2e/envelopes", "bob", false, 200,
    { ns: "TRUST_ROOMS", room: "t1/bob", path: "/e2e/envelopes", search: "" }],
  ["PUT", "/trust/e2e/recovery", "alice", false, 200,
    { ns: "TRUST_ROOMS", room: "t1/alice", path: "/e2e/recovery", search: "" }],
  ["PUT", "/trust/e2e/policy", "alice", false, 200,
    { ns: "TRUST_ROOMS", room: "t1/alice", path: "/e2e/policy", search: "" }],
  ["GET", "/trust/e2e", undefined, false, 401],
  ["GET", "/trust", "alice", false, 404],
  // Forwarded like every /trust/* path, but carrying the user header, which
  // the room's internal subscriber read refuses (orphan-sweep.workerd.test.ts).
  ["GET", "/trust/internal/subscribers", "alice", false, 200,
    { ns: "TRUST_ROOMS", room: "t1/alice", path: "/internal/subscribers", search: "" }],

  // Operator sweep: 404 while ORPHAN_SWEEP_SECRET is unset, never reaching
  // bearer auth or a room, whatever the caller presents.
  ["POST", "/ops/orphan-sweep", undefined, false, 404],
  ["POST", "/ops/orphan-sweep", "alice", false, 404],
  ["GET", "/ops/orphan-sweep/report?runId=2026-11-28-00000000", "alice", false, 404],
  ["GET", "/ops/other", undefined, false, 401],

  ["PUT", "/attachments/a1", "alice", false, 200],
  ["GET", "/attachments/a1", "alice", false, 404],
  ["PUT", "/attachments", "alice", false, 404]
];

describe("orphan sweep operator route", () => {
  const SECRET = "s".repeat(40);
  const call = (env: Env, auth?: string, path = "/ops/orphan-sweep", init: RequestInit = { method: "POST", body: "{}" }) =>
    worker.fetch(new Request(`https://edge.test${path}`, {
      ...init, headers: { ...(auth === undefined ? {} : { authorization: auth }), [AUTH_USER_HEADER]: "victim" }
    }), env);
  it("is 404 while the secret is unset or too short, 401 without or with a wrong secret", async () => {
    const { env, forwarded } = routingEnv();
    expect((await call(env, `Bearer ${SECRET}`)).status).toBe(404);
    const short = { ...env, ORPHAN_SWEEP_SECRET: "short" } as Env;
    expect((await call(short, "Bearer short")).status).toBe(404);
    const on = { ...env, ORPHAN_SWEEP_SECRET: SECRET } as Env;
    expect((await call(on)).status).toBe(401);
    expect((await call(on, "Bearer wrong")).status).toBe(401);
    expect((await call(on, `Bearer ${SECRET}x`)).status).toBe(401);
    expect((await call(on, SECRET)).status).toBe(401);
    // A user's JWT bearer is not the secret either.
    expect((await call(on, "Bearer alice")).status).toBe(401);
    expect(forwarded).toEqual([]);
  });
  it("with the secret: needs a family, refuses other methods", async () => {
    const { env, forwarded } = routingEnv();
    const on = { ...env, ORPHAN_SWEEP_SECRET: SECRET } as Env;
    const noFamily = await call(on, `Bearer ${SECRET}`);
    expect(noFamily.status).toBe(400);
    expect(await noFamily.json()).toMatchObject({ error: "bad_family" });
    expect((await call(on, `Bearer ${SECRET}`, "/ops/orphan-sweep", { method: "GET" })).status).toBe(405);
    expect((await call(on, `Bearer ${SECRET}`, "/ops/orphan-sweep/report", { method: "POST" })).status).toBe(405);
    expect((await call(on, `Bearer ${SECRET}`, "/ops/orphan-sweep/report?runId=bad", { method: "GET" })).status).toBe(400);
    // Delete without a dry run's report does nothing.
    const bare = await call(on, `Bearer ${SECRET}`, "/ops/orphan-sweep", { method: "POST", body: JSON.stringify({ mode: "delete", family: "chat2" }) });
    expect(bare.status).toBe(400);
    expect(await bare.json()).toMatchObject({ error: "run_id_required" });
    expect(forwarded).toEqual([]);
  });
});

describe("route table", () => {
  it.each(ROUTES)("%s %s (token %s, upgrade %s) → %i", async (method, path, token, upgrade, status, forward) => {
    const { env, forwarded } = routingEnv();
    const headers: Record<string, string> = { [AUTH_USER_HEADER]: "victim" };
    if (token) headers.authorization = `Bearer ${token}`;
    if (upgrade) headers.upgrade = "websocket";
    const response = await worker.fetch(new Request(`https://edge.test${path}`, { method, headers }), env);
    expect(response.status).toBe(status);
    if (!forward) {
      expect(forwarded).toEqual([]);
      return;
    }
    expect(forwarded).toHaveLength(1);
    const { search, ...rest } = forward;
    expect(forwarded[0]).toMatchObject({ ...rest, method, user: token?.split("@")[0] });
    if (typeof search === "string") expect(forwarded[0]?.search).toBe(search);
    else expect(forwarded[0]?.search).toMatch(search);
  });

  it("serves public and blob bodies with their cache policy", async () => {
    const { env, blobReads } = routingEnv();
    const get = (path: string, method = "GET", token?: string) => worker.fetch(new Request(
      `https://edge.test${path}`, { method, headers: token ? { authorization: `Bearer ${token}` } : {} }), env);

    const health = await get("/health");
    expect(await health.json()).toEqual({ ok: true, auth: "dev" });

    const install = await get("/install.sh");
    expect(install.headers.get("content-type")).toBe("application/x-sh");
    expect(install.headers.get("cache-control")).toBe("public, max-age=0, must-revalidate");
    expect(await (await get("/install.sh", "HEAD")).text()).toBe("");

    const release = await get("/releases/stable/latest.txt");
    expect(Object.fromEntries(release.headers)).toMatchObject({
      "content-type": "text/plain; charset=utf-8",
      "content-length": "2",
      "cache-control": "public, max-age=60",
      etag: "\"stable/latest.txt\"",
      "access-control-allow-origin": "*"
    });
    expect(await release.text()).toBe("ok");
    expect(await (await get("/releases/stable/latest.txt", "HEAD")).text()).toBe("");

    const blob = await get("/blob/c1/m1%23c1", "GET", "alice");
    expect(Object.fromEntries(blob.headers)).toMatchObject({
      "content-type": "text/plain",
      etag: "\"blob/alice/c1/m1#c1\"",
      "cache-control": "private, max-age=300"
    });
    expect(await blob.text()).toBe("ok");
    expect(await (await get("/blob/c1/m1%23c1", "HEAD", "alice")).text()).toBe("");
    expect(blobReads).toEqual(["get blob/alice/c1/m1#c1", "head blob/alice/c1/m1#c1"]);

    expect(await (await get("/attachments/a1", "PUT", "alice")).json()).toEqual({ ok: true });
  });
});
