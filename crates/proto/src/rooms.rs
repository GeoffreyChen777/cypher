//! Which registry rows own sync rooms (`protocol/vectors/room-owners-v1.json`,
//! docs/design/cloud-delete.md §5.1).
//!
//! A doc the engine syncs through the Edge lives in a ChatRoom named after
//! its id (`chat2/<id>`, and `e2e1/<id>` once encrypted). Every such doc
//! belongs to one registry row: a chat to its `chats` row, a memory store
//! and its archive to the store's `memoryStores` row. The Edge's orphan
//! sweep knows a room is someone's only through this table, so a new kind
//! of row whose docs sync through ChatRooms must be added to
//! [`ROOM_OWNERS`] and to the vector file (the Edge mirrors it in
//! `apps/edge/src/registry/room-owners.ts`); a kind in neither the table
//! nor the file's `notRoomOwning` list fails `tests/room_owners_vectors.rs`.

use crate::KIND_MEMORY_STORES;

/// Registry row kind of a chat (`cypher-doc`'s registry names it too).
pub const KIND_CHATS: &str = "chats";

/// One doc id a row owns, named from the row id: its first `max_chars`
/// characters (all of it when `None`), then `suffix`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocRule {
    pub max_chars: Option<usize>,
    pub suffix: &'static str,
}

impl DocRule {
    /// The row id itself.
    pub const ROW_ID: Self = Self {
        max_chars: None,
        suffix: "",
    };

    /// The doc id this rule names for row `id`.
    pub fn apply(&self, id: &str) -> String {
        let head: String = match self.max_chars {
            Some(max) => id.chars().take(max).collect(),
            None => id.to_string(),
        };
        format!("{head}{}", self.suffix)
    }
}

/// A memory store's archive ([`crate::MemoryScope::archive_id`]): the store
/// id cut to 120 characters, then `-archive`, so it fits the 128-character
/// room id the store id does.
pub const MEMORY_ARCHIVE: DocRule = DocRule {
    max_chars: Some(120),
    suffix: "-archive",
};

/// How long a row's rooms live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomLifecycle {
    /// Live, tombstoned, then wiped by the Edge's deferred wipe (`chats`).
    Chat,
    /// Every row, live or tombstoned, keeps its rooms: nothing deletes them.
    Kept,
}

/// A registry row kind whose rows own rooms, and the doc ids they own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoomOwner {
    pub kind: &'static str,
    pub lifecycle: RoomLifecycle,
    pub docs: &'static [DocRule],
}

/// Every registry row kind whose rows own rooms.
pub const ROOM_OWNERS: &[RoomOwner] = &[
    RoomOwner {
        kind: KIND_CHATS,
        lifecycle: RoomLifecycle::Chat,
        docs: &[DocRule::ROW_ID],
    },
    RoomOwner {
        kind: KIND_MEMORY_STORES,
        lifecycle: RoomLifecycle::Kept,
        docs: &[DocRule::ROW_ID, MEMORY_ARCHIVE],
    },
];

/// The doc ids (room ids) a row of `kind` with `id` owns; none when the kind
/// owns no room.
pub fn room_doc_ids(kind: &str, id: &str) -> Vec<String> {
    ROOM_OWNERS
        .iter()
        .filter(|owner| owner.kind == kind)
        .flat_map(|owner| owner.docs.iter().map(|rule| rule.apply(id)))
        .collect()
}
