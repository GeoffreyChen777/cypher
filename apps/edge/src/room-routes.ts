/**
 * Authenticated Durable Object routes, one table entry per room kind:
 *
 *   /chat2/:chatId/…      → CHAT_ROOMS     `chat2/{chatId}`
 *   /e2e1/:chatId/…       → CHAT_ROOMS     `e2e1/{chatId}` (`mode=e2e1`)
 *   /registry/:orgId/…    → REGISTRY_ROOMS `reg1/{orgId}/{userId}`
 *   /device/:deviceId/…   → DEVICE_ROOMS   `d2/{deviceId}`
 *   /bots/:botRoomId/…    → BOT_ROOMS      `bot1/{botRoomId}`
 *
 * A sub-route matches the segments after the room id; the forwarded path is
 * those matched segments, and the forwarded query is empty unless the entry
 * says otherwise. The DO trusts the stamped user header (router.ts forward).
 */
import type { Verified } from "./auth/auth";
import { json } from "./env";
import { ID_RE, SIDECAR_NAME_RE } from "./identifiers";
import { deviceParam, forward, requireWebSocket, type AuthedContext } from "./router";

interface SubRoute {
  /** Segments after the room id: a literal, or a pattern for a parameter. */
  path: readonly (string | RegExp)[];
  /** Allowed methods; any method when omitted. */
  methods?: readonly string[];
  /** Match only when nothing follows `path`; trailing segments are ignored otherwise. */
  exact?: boolean;
  /** Answer 426 unless the request is a WebSocket upgrade. */
  websocket?: boolean;
  /** Query forwarded to the DO: the caller's own (`"keep"`) or a computed one. */
  search?: "keep" | ((url: URL, id: string) => string);
}

interface RoomRoute {
  prefix: string;
  binding: "CHAT_ROOMS" | "REGISTRY_ROOMS" | "DEVICE_ROOMS" | "BOT_ROOMS";
  room: (id: string, auth: Verified) => string;
  /** Checked before any sub-route; a response ends the request. */
  guard?: (id: string, auth: Verified) => Response | undefined;
  /** Own every sub-path: unmatched ones answer 404 here instead of falling
   * through, and a bare `/:prefix/:id` falls through untouched. */
  closed?: boolean;
  subs: readonly SubRoute[];
}

const botRoom = (_url: URL, botRoomId: string) => `?room=${botRoomId}`;

/** The ChatRoom's mode parameter (chat/chat-room.ts). Set only by the route
 * table: a client's own `mode` is dropped on every chat route, so a plaintext
 * room can't be told it is an encrypted one or the other way round. */
const MODE_PARAM = "mode";

/** The caller's query without `mode`, plus `extra` pairs. */
const keepQuery = (url: URL, extra: Record<string, string> = {}): string => {
  if (!url.searchParams.has(MODE_PARAM) && Object.keys(extra).length === 0) return url.search;
  const params = new URLSearchParams(url.search);
  params.delete(MODE_PARAM);
  for (const [key, value] of Object.entries(extra)) params.set(key, value);
  const text = params.toString();
  return text === "" ? "" : `?${text}`;
};

/** docs/design/e2e-chats.md §5.1: the encrypted twin of every chat2 sub-route
 * except the host-published sidecars. */
const E2E1_MODE = { [MODE_PARAM]: "e2e1" };

const ROOM_ROUTES: readonly RoomRoute[] = [
  {
    // docs/design/chat2-sync.md B: dumb log relays, one per chat. Chat ids are
    // client-minted, so ownership is claimed on first join inside the DO.
    prefix: "chat2",
    binding: "CHAT_ROOMS",
    room: (chatId) => `chat2/${chatId}`,
    closed: true,
    subs: [
      { path: ["ws"], exact: true, websocket: true, search: (url, chatId) => `?chatId=${chatId}${deviceParam(url)}` },
      // Query carries through (`seqCovered` on POST /checkpoint), as do
      // headers (`x-chat2-frontier`, `range`).
      { path: ["checkpoint"], methods: ["GET", "POST"], exact: true, search: (url) => keepQuery(url) },
      { path: ["rows"], methods: ["GET", "POST"], exact: true, search: (url) => keepQuery(url) },
      { path: ["tail"], methods: ["GET", "PUT"], exact: true, search: (url) => keepQuery(url) },
      { path: ["diff"], methods: ["GET", "PUT"], exact: true, search: (url) => keepQuery(url) },
      { path: ["stats"], methods: ["GET"], exact: true, search: (url) => keepQuery(url) },
      { path: ["reset"], methods: ["POST"], exact: true, search: (url) => keepQuery(url) },
      // docs/design/e2e-chats.md §5.2: the plaintext stub of an encrypted
      // chat. The room deletes its own R2 backup and the chat's tool-output
      // blobs, so it needs the chat id.
      { path: ["stub"], methods: ["POST"], exact: true, search: (_url, chatId) => `?chatId=${chatId}` }
    ]
  },
  {
    // docs/design/e2e-chats.md §5.1: an encrypted chat's content, in the same
    // ChatRoom class under its own name. The room accepts only envelopes.
    prefix: "e2e1",
    binding: "CHAT_ROOMS",
    room: (chatId) => `e2e1/${chatId}`,
    closed: true,
    subs: [
      {
        path: ["ws"],
        exact: true,
        websocket: true,
        search: (url, chatId) => `?chatId=${chatId}${deviceParam(url)}&${MODE_PARAM}=e2e1`
      },
      { path: ["checkpoint"], methods: ["GET", "POST"], exact: true, search: (url) => keepQuery(url, E2E1_MODE) },
      { path: ["rows"], methods: ["GET", "POST"], exact: true, search: (url) => keepQuery(url, E2E1_MODE) },
      { path: ["stats"], methods: ["GET"], exact: true, search: (url) => keepQuery(url, E2E1_MODE) },
      { path: ["reset"], methods: ["POST"], exact: true, search: (url) => keepQuery(url, E2E1_MODE) }
    ]
  },
  {
    // docs/design/registry-sync.md: the caller's WorkOS org claim must match
    // the URL, and the room is derived from the caller's own user id.
    // `reg1` = first registry generation.
    prefix: "registry",
    binding: "REGISTRY_ROOMS",
    room: (orgId, auth) => `reg1/${orgId}/${auth.userId}`,
    guard: (orgId, auth) => (auth.orgId === orgId ? undefined : json({ error: "forbidden" }, 403)),
    subs: [
      { path: ["notifications", /^(?:settings|activity|event|register|unregister)$/], exact: true },
      // `org` lets the room name itself (`reg1/{org}/{user}`) when it
      // subscribes to the user's TrustRoom for chain-head pushes (T1,
      // docs/design/do-cost.md). The id already matched ID_RE.
      { path: ["ws"], websocket: true, search: (url, orgId) => `?org=${orgId}${deviceParam(url)}` },
      { path: ["stats"], methods: ["GET"] },
      // Repair/inspection read: the full current row table.
      { path: ["rows"], methods: ["GET"], search: "keep" },
      { path: ["push"], methods: ["POST"], search: "keep" },
      // Operator wipe: clients detect the seq regression on their next hello
      // and re-seed the table from local rows with original clocks.
      { path: ["reset"], methods: ["POST"] }
    ]
  },
  {
    // `d2/` = the WorkOS staging→production identity break: a fresh namespace
    // let production user ids claim fresh rooms.
    prefix: "device",
    binding: "DEVICE_ROOMS",
    room: (deviceId) => `d2/${deviceId}`,
    subs: [
      {
        path: ["ws"],
        websocket: true,
        search: (url) => {
          const role = url.searchParams.get("role") === "host" ? "host" : "client";
          const connId = url.searchParams.get("connId") ?? crypto.randomUUID();
          return `?role=${role}&connId=${encodeURIComponent(connId)}`;
        }
      },
      { path: ["sidecar", SIDECAR_NAME_RE] },
      { path: ["status"] },
      // Durable command nudge: delivered live if the host is connected, else
      // queued in the DO and replayed on the host's next join.
      { path: ["nudge"], methods: ["POST"] }
    ]
  },
  {
    // docs/design/agent-bots.md §11.3: one room per networked bot, claimed
    // on publish and owner-only after. Only these owner routes are forwarded;
    // the rooms' DO-to-DO `/peer/*` paths are never reachable from here. The
    // room learns its own id from `?room=`.
    prefix: "bots",
    binding: "BOT_ROOMS",
    room: (botRoomId) => `bot1/${botRoomId}`,
    closed: true,
    subs: [
      { path: ["publish"], methods: ["POST"], exact: true, search: botRoom },
      { path: ["inbox"], methods: ["GET"], exact: true, search: botRoom },
      { path: ["invites"], methods: ["POST"], exact: true, search: botRoom },
      { path: ["invites", ID_RE], methods: ["DELETE"], exact: true, search: botRoom },
      { path: ["connect"], methods: ["POST"], exact: true, search: botRoom },
      { path: ["connections", ID_RE], methods: ["DELETE"], exact: true, search: botRoom },
      { path: ["ask"], methods: ["POST"], exact: true, search: botRoom },
      { path: ["answer"], methods: ["POST"], exact: true, search: botRoom },
      { path: ["state"], methods: ["POST"], exact: true, search: botRoom },
      { path: ["ack"], methods: ["POST"], exact: true, search: botRoom }
    ]
  }
];

const matches = (sub: SubRoute, rest: readonly string[], method: string): boolean => {
  if (sub.methods && !sub.methods.includes(method)) return false;
  if (sub.exact ? rest.length !== sub.path.length : rest.length < sub.path.length) return false;
  return sub.path.every((segment, i) => {
    const part = rest[i];
    if (part === undefined) return false;
    return typeof segment === "string" ? part === segment : segment.test(part);
  });
};

export const handleRoomRoute = ({ request, env, url, parts, auth }: AuthedContext): Response | Promise<Response> | undefined => {
  const [prefix, id, ...rest] = parts;
  const route = ROOM_ROUTES.find((candidate) => candidate.prefix === prefix);
  if (!route || id === undefined || !ID_RE.test(id)) return undefined;
  if (route.closed && rest.length === 0) return undefined;
  const denied = route.guard?.(id, auth);
  if (denied) return denied;
  const sub = route.subs.find((candidate) => matches(candidate, rest, request.method));
  if (!sub) return route.closed ? json({ error: "not found" }, 404) : undefined;
  if (sub.websocket) {
    const refused = requireWebSocket(request);
    if (refused) return refused;
  }
  const path = `/${rest.slice(0, sub.path.length).join("/")}`;
  const search = sub.search === "keep" ? url.search : (sub.search?.(url, id) ?? "");
  return forward(env[route.binding], route.room(id, auth), request, auth.userId, path, search);
};

