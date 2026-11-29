/**
 * Wiping one deleted chat's cloud data (docs/design/cloud-delete.md): its
 * ChatRoom storage and its R2 objects. Two building blocks, shared by the
 * RegistryRoom's deferred wipe (registry/chat-wipes.ts) and any operator
 * sweep that finds orphaned rooms by DO id:
 *
 * - `wipeChatRoom(ns, id, owner?)` — Worker-internal call into one ChatRoom
 *   that clears every table and the alarm (`ChatRoom.internalWipe`);
 * - `deleteChatR2(bucket, target)` — every R2 key family a chat owns.
 *
 * Neither is reachable from a client: the chat2 route forwards a closed list
 * of sub-paths (room-routes.ts) and the ChatRoom refuses the internal path
 * whenever the Worker's user header is present.
 */
import { ID_RE } from "../identifiers";

/** The ChatRoom name prefixes a chat can have: its plaintext room (or, once
 * encrypted, its stub) and its encrypted room (docs/design/e2e-chats.md §5).
 * The same `idFromName` routing as `/chat2/:chatId/*` and `/e2e1/:chatId/*`
 * (room-routes.ts). */
export const CHAT_ROOM_PREFIXES = ["chat2", "e2e1"] as const;
export type ChatRoomPrefix = (typeof CHAT_ROOM_PREFIXES)[number];

/** ChatRoom name for a chat id in one of its rooms. */
export const chatRoomName = (chatId: string, prefix: ChatRoomPrefix = "chat2"): string => `${prefix}/${chatId}`;

/** Every ChatRoom name of a chat: `["chat2/…", "e2e1/…"]`. */
export const chatRoomNames = (chatId: string): string[] => CHAT_ROOM_PREFIXES.map((prefix) => chatRoomName(chatId, prefix));

export const chatRoomId = (ns: DurableObjectNamespace, chatId: string, prefix: ChatRoomPrefix = "chat2"): DurableObjectId =>
  ns.idFromName(chatRoomName(chatId, prefix));

/** Internal wipe path on ChatRoom. Never forwarded by the Worker. */
export const CHAT_WIPE_PATH = "/internal/wipe";
/** The user the caller believes owns the room. Absent = operator sweep (no
 * owner check). */
export const CHAT_WIPE_OWNER_HEADER = "x-cypher-wipe-owner";
/** Epoch ms: refuse the wipe (409 `active`) when the room has a live socket
 * or any log row / checkpoint at or after this instant. The orphan sweep's
 * idle guard, checked inside the room so it cannot race a straggler. */
export const CHAT_WIPE_QUIET_HEADER = "x-cypher-wipe-quiet-since";
/** Internal read-only probe on ChatRoom (owner, activity, size). Never
 * forwarded by the Worker; used by the orphan sweep (ops/orphan-sweep.ts). */
export const CHAT_PROBE_PATH = "/internal/probe";

/** What `CHAT_PROBE_PATH` answers. */
export interface ChatRoomProbe {
  owner: string | null;
  headSeq: number;
  rowCount: number;
  rowBytes: number;
  blobBytes: number;
  /** Newest log row or checkpoint commit (epoch ms), 0 = none. */
  lastActivityAt: number;
  sockets: number;
  alarm: number | null;
  /** SQLite database size in bytes: what the room bills as stored data. */
  databaseSize: number;
  /** The room's mode (chat-room.ts): `chat2`, `e2e1` or `stub`. */
  mode?: string;
}

/** Per-chat R2 key families (docs/design/cloud-delete.md §1). */
export const chatR2Keys = {
  /** Nightly ChatRoom backup — keyed by the room's DO id (hex). An `e2e1`
   * room is a ChatRoom too: its backup has the same family, under its own
   * DO id. */
  backup: (doId: string) => `backup/chat2/${doId}/latest.json`,
  /** Retired s2 SessionRoom backup — keyed by chat id. Exact key only: a
   * prefix listing of `backup/{chatId}/` would match `backup/chat2/` or
   * `backup/registry/` for a chat id of `chat2` or `registry`. */
  legacyBackup: (chatId: string) => `backup/${chatId}/latest.loro`,
  /** Read-only tool-output sidecars — keyed by owner user id + chat id. */
  toolBlobPrefix: (userId: string, chatId: string) => `blob/${userId}/${chatId}/`
};

export type RoomWipeOutcome =
  /** Storage cleared (or there was none). `owner` is who owned it. With
   * `wipeChatRooms`, `owner` is the chat2 room's and `foreign` names the
   * rooms that another user owns and were left alone. */
  | { ok: true; owner: string | null; foreign?: ChatRoomPrefix[] }
  /** Owned by somebody else: left untouched. Not retryable. */
  | { ok: false; foreign: true }
  /** Active since the caller's `quietSince`: left untouched. */
  | { ok: false; foreign: false; active: true; error: "active" }
  /** Transport/runtime failure: retry later. */
  | { ok: false; foreign: false; error: string };

/** Wipe one ChatRoom by DO id. `owner` set ⇒ refused unless the room is
 * unclaimed or claimed by that user. Idempotent: a second call finds an
 * empty room and leaves it empty. */
export const wipeChatRoom = async (
  ns: DurableObjectNamespace,
  id: DurableObjectId,
  owner?: string,
  options: { quietSince?: number } = {}
): Promise<RoomWipeOutcome> => {
  const headers = new Headers();
  if (owner !== undefined) headers.set(CHAT_WIPE_OWNER_HEADER, owner);
  if (options.quietSince !== undefined) headers.set(CHAT_WIPE_QUIET_HEADER, String(options.quietSince));
  let response: Response;
  try {
    response = await ns.get(id).fetch(`https://chat${CHAT_WIPE_PATH}`, { method: "POST", headers });
  } catch (err) {
    return { ok: false, foreign: false, error: String(err) };
  }
  if (response.status === 409) {
    const body = (await response.json().catch(() => ({}))) as { error?: unknown };
    return body.error === "active" ? { ok: false, foreign: false, active: true, error: "active" } : { ok: false, foreign: true };
  }
  if (!response.ok) return { ok: false, foreign: false, error: `status ${response.status}` };
  const body = (await response.json().catch(() => ({}))) as { owner?: unknown };
  return { ok: true, owner: typeof body.owner === "string" ? body.owner : null };
};

/** Wipe every room of a chat (`chatRoomNames`), each with the owner check.
 * `foreign` when no room is `owner`'s and at least one is somebody else's
 * (the chat id is another user's chat: nothing of it is ours to delete); a
 * transport failure in either → error (both wipes are idempotent, so the
 * caller retries the pair). */
export const wipeChatRooms = async (
  ns: DurableObjectNamespace,
  chatId: string,
  owner: string
): Promise<RoomWipeOutcome> => {
  const owners = new Map<ChatRoomPrefix, string | null>();
  const foreign: ChatRoomPrefix[] = [];
  for (const prefix of CHAT_ROOM_PREFIXES) {
    const outcome = await wipeChatRoom(ns, chatRoomId(ns, chatId, prefix), owner);
    if (!outcome.ok && outcome.foreign) {
      foreign.push(prefix);
      continue;
    }
    if (!outcome.ok) return outcome;
    owners.set(prefix, outcome.owner);
  }
  const ours = [...owners.values()].some((value) => value === owner);
  if (foreign.length > 0 && !ours) return { ok: false, foreign: true };
  return { ok: true, owner: owners.get("chat2") ?? null, ...(foreign.length > 0 ? { foreign } : {}) };
};

/** Read one ChatRoom's probe by DO id. Throws on a transport or status
 * failure (the caller reports the candidate as unverified). */
export const probeChatRoom = async (ns: DurableObjectNamespace, id: DurableObjectId): Promise<ChatRoomProbe> => {
  const response = await ns.get(id).fetch(`https://chat${CHAT_PROBE_PATH}`);
  if (!response.ok) throw new Error(`probe status ${response.status}`);
  return (await response.json()) as ChatRoomProbe;
};

export interface ChatR2Target {
  /** The ChatRoom's DO id (hex): its nightly backup. */
  doId?: string;
  /** More ChatRoom DO ids (a chat's `e2e1` room): their nightly backups. */
  doIds?: readonly string[];
  /** Chat id (registry row id) for the chat-id-keyed families. */
  chatId?: string;
  /** The owner's user id: with `chatId`, the per-user tool-output prefix. */
  userId?: string;
  /** Also delete the retired s2 backup `backup/{chatId}/latest.loro`. Its key
   * carries no user, so pass this only once ownership of the chat id is
   * confirmed (the ChatRoom answered with this user as its owner). */
  legacy?: boolean;
}

/** R2 `delete` takes at most 1000 keys per call. */
const R2_DELETE_MAX = 1000;

/** Delete every R2 object the target names. Returns how many keys were sent
 * for deletion (R2 deletes are idempotent: a missing key is not an error).
 * Throws on an R2 failure so the caller retries. */
export const deleteChatR2 = async (bucket: R2Bucket, target: ChatR2Target): Promise<number> => {
  const keys: string[] = [];
  for (const doId of [target.doId, ...(target.doIds ?? [])]) {
    if (doId !== undefined && /^[0-9a-f]{64}$/.test(doId)) keys.push(chatR2Keys.backup(doId));
  }
  const chatId = target.chatId !== undefined && ID_RE.test(target.chatId) ? target.chatId : undefined;
  if (chatId !== undefined && target.legacy === true) keys.push(chatR2Keys.legacyBackup(chatId));
  if (chatId !== undefined && target.userId !== undefined && target.userId !== "" && !target.userId.includes("/")) {
    const prefix = chatR2Keys.toolBlobPrefix(target.userId, chatId);
    let cursor: string | undefined;
    do {
      const page = await bucket.list({ prefix, limit: R2_DELETE_MAX, ...(cursor ? { cursor } : {}) });
      for (const object of page.objects) keys.push(object.key);
      cursor = page.truncated ? page.cursor : undefined;
    } while (cursor !== undefined);
  }
  for (let i = 0; i < keys.length; i += R2_DELETE_MAX) {
    await bucket.delete(keys.slice(i, i + R2_DELETE_MAX));
  }
  return keys.length;
};
