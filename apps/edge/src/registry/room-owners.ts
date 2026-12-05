/**
 * Which registry rows own sync rooms (protocol/vectors/room-owners-v1.json,
 * docs/design/cloud-delete.md §5.1). Mirror of the engine's table
 * (crates/proto/src/rooms.rs); room-owners.test.ts holds both to the file.
 *
 * Every doc the engine syncs through a ChatRoom (`chat2/<doc id>`, and
 * `e2e1/<doc id>` once encrypted) belongs to one registry row: a chat to its
 * `chats` row, a memory store and its archive to the store's `memoryStores`
 * row. The orphan sweep knows a ChatRoom is someone's only through this
 * table, so a new kind of row whose docs sync through ChatRooms must be added
 * here (and to the vector file, which the Rust test checks against every
 * declared row kind), or its rooms read as orphans.
 */

/** One doc id a row owns, named from the row id: its first `maxChars`
 * characters (all of it when absent), then `suffix`. `{}` is the row id. */
export interface DocRule {
  maxChars?: number;
  suffix?: string;
}

/**
 * - `chat`: live, tombstoned, then wiped by the deferred wipe (`chats` only;
 *   registry/chat-wipes.ts). The sweep reads its live/tombstone/wipe state.
 * - `kept`: every row of the kind, live or tombstoned, keeps its rooms; the
 *   sweep never deletes them.
 */
export type RoomLifecycle = "chat" | "kept";

export interface RoomOwner {
  kind: string;
  lifecycle: RoomLifecycle;
  docs: readonly DocRule[];
}

export const ROOM_OWNERS: readonly RoomOwner[] = [
  { kind: "chats", lifecycle: "chat", docs: [{}] },
  // A store's own doc and its archive (`MemoryScope::archive_id`).
  { kind: "memoryStores", lifecycle: "kept", docs: [{}, { maxChars: 120, suffix: "-archive" }] }
];

/** The kinds whose rooms the sweep keeps whatever their rows' state. */
export const KEPT_ROOM_KINDS: readonly string[] = ROOM_OWNERS.filter((o) => o.lifecycle === "kept").map((o) => o.kind);

/** Characters as Rust counts them (Unicode scalar values, not UTF-16 units). */
const applyRule = (rule: DocRule, id: string): string =>
  (rule.maxChars === undefined ? id : Array.from(id).slice(0, rule.maxChars).join("")) + (rule.suffix ?? "");

/** The doc ids (room ids) a row of `kind` with `id` owns; none when the kind
 * owns no room. */
export const roomDocIds = (kind: string, id: string): string[] =>
  ROOM_OWNERS.filter((o) => o.kind === kind).flatMap((o) => o.docs.map((rule) => applyRule(rule, id)));
