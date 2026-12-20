//! The registry side of end-to-end encryption (docs/design/e2e-chats.md §6):
//! the sealer the replica seals and unseals with, the rows' `e2e` fields,
//! and what the room reports about other devices (`state.clients`).

use super::*;

/// The registry row whose `e2e` field keys a synced doc
/// ([`WorkspaceHost::doc_e2e`]).
#[derive(Debug, Clone)]
pub struct DocKey {
    pub kind: &'static str,
    /// The row's id: the doc's own, or the store's for its archive.
    pub id: String,
    pub e2e: cypher_e2e::RowE2e,
}

impl WorkspaceHost {
    /// Give the replica its key opener (the engine's key ring). Readers see
    /// encrypted rows in plaintext from now on, writes to them are sealed.
    pub fn set_sealer(&self, sealer: Arc<dyn cypher_doc::Sealer>) {
        self.mutate(|doc| doc.set_sealer(sealer));
    }

    /// The `e2e` field of `kind/id` (`chats`, `bots`, `memoryStores`).
    pub fn row_e2e(&self, kind: &str, id: &str) -> Option<cypher_e2e::RowE2e> {
        self.read(|doc| doc.row_e2e(kind, id))
    }

    /// Whether this device can both open and seal `kind/id` right now.
    pub(crate) fn can_open_and_seal_row(&self, kind: &str, id: &str) -> bool {
        self.read(|doc| doc.can_open_and_seal_row(kind, id))
    }

    /// Whether a sealer is currently attached to the registry replica.
    pub(crate) fn has_sealer(&self) -> bool {
        self.read(|doc| doc.has_sealer())
    }

    /// Whether `chat_id`'s content lives in its `e2e1` room.
    pub fn chat_encrypted(&self, chat_id: &str) -> bool {
        self.read(|doc| doc.chat_encrypted(chat_id))
    }

    /// The row that keys a synced doc, and its `e2e` field: the row that
    /// owns the doc by the room-owner table (`cypher_proto::rooms`): the
    /// chat's own `chats` row, or a memory store's `memoryStores` row, for
    /// the store's doc and for its archive's (§9.5). An archive is
    /// encrypted exactly when its store is, under the store's keys.
    pub fn doc_e2e(&self, doc_id: &str) -> Option<DocKey> {
        self.read(|doc| {
            let (kind, id) = doc.doc_owner(doc_id)?;
            let e2e = doc.row_e2e(kind, &id)?;
            Some(DocKey { kind, id, e2e })
        })
    }

    /// The live row that owns the synced doc `doc_id` (its kind and id).
    pub fn doc_owner(&self, doc_id: &str) -> Option<(&'static str, String)> {
        self.read(|doc| doc.doc_owner(doc_id))
    }

    /// Whether the doc `doc_id` (a chat or a memory store) lives in its
    /// `e2e1` room.
    pub fn doc_encrypted(&self, doc_id: &str) -> bool {
        self.doc_e2e(doc_id)
            .is_some_and(|key| key.e2e.state == cypher_e2e::RowState::On)
    }

    /// §9.3 step 4: switch a converting row to `on` and seal its text and
    /// the rows its key seals. `false` when the row doesn't exist or isn't
    /// being converted.
    pub fn switch_row_on(&self, kind: &str, id: &str, at: u64) -> Result<bool, EngineError> {
        Ok(self.mutate(|doc| doc.switch_row_on(kind, id, at))?)
    }

    /// A conversion cancelled before its switch: drop the row's `e2e`.
    pub fn clear_row_e2e(&self, kind: &str, id: &str) -> Result<bool, EngineError> {
        Ok(self.mutate(|doc| doc.clear_row_e2e(kind, id))?)
    }

    /// Whether the owner asked to encrypt `chat_id` (`encryptRequestedAt`,
    /// §9.3 step 1) and hasn't withdrawn it.
    pub fn encrypt_requested(&self, chat_id: &str) -> bool {
        self.record_field_set("chats", chat_id, "encryptRequestedAt")
    }

    /// Whether `kind/id` holds a non-null `field` (fields the typed rows
    /// don't carry, like a memory store's `encryptRequestedAt`).
    pub fn record_field_set(&self, kind: &str, id: &str, field: &str) -> bool {
        self.read(|doc| {
            doc.raw_row(kind, id)
                .and_then(|row| row.fields.get(field).cloned())
                .is_some_and(|value| !value.is_null())
        })
    }

    /// Ticks on every registry change (local or from the room).
    pub fn watch_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.inner.changed_tx.subscribe()
    }

    /// Write a row's `e2e` field (only its host does). `false` when the row
    /// doesn't exist or the write failed.
    pub fn set_row_e2e(&self, kind: &str, id: &str, e2e: &cypher_e2e::RowE2e) -> bool {
        self.mutate(|doc| doc.set_row_e2e(kind, id, e2e))
            .unwrap_or_else(|err| {
                tracing::warn!(kind, row = id, error = %err, "e2e: row key write failed");
                false
            })
    }

    /// Every encrypted `chats`, `bots` and `memoryStores` row this device
    /// hosts, with its `e2e` field (the rows a rotation re-keys, §3.6).
    pub fn hosted_encrypted_rows(&self) -> Vec<(String, String, cypher_e2e::RowE2e)> {
        let device = self.device_id().to_string();
        self.read(|doc| {
            let mut out = Vec::new();
            for chat in doc.read_chats().unwrap_or_default() {
                if chat.device_id == device
                    && let Some(e2e) = doc.row_e2e("chats", &chat.id)
                {
                    out.push(("chats".to_string(), chat.id, e2e));
                }
            }
            for bot in doc.read_bots().unwrap_or_default() {
                if bot.host_device_id == device
                    && let Some(e2e) = doc.row_e2e("bots", &bot.id)
                {
                    out.push(("bots".to_string(), bot.id, e2e));
                }
            }
            for store in
                doc.read_records::<cypher_proto::MemoryStore>(cypher_proto::KIND_MEMORY_STORES)
            {
                if store.host_device_id == device
                    && let Some(e2e) = doc.row_e2e(cypher_proto::KIND_MEMORY_STORES, &store.id)
                {
                    out.push((cypher_proto::KIND_MEMORY_STORES.to_string(), store.id, e2e));
                }
            }
            out
        })
    }

    /// Seal again whatever a shipped client wrote in plaintext over a sealed
    /// field (§6.2). Returns how many rows were rewritten.
    pub fn reseal_due(&self) -> usize {
        let due = self.read(|doc| doc.has_sealer());
        if !due {
            return 0;
        }
        self.mutate(|doc| doc.reseal_due())
    }

    /// The row of `kind/id` as it travels (sealed fields sealed): what the
    /// Edge stores, for tests and diagnostics.
    pub fn raw_row(&self, kind: &str, id: &str) -> Option<cypher_doc::RegistryRow> {
        self.read(|doc| doc.raw_row(kind, id))
    }

    /// Write, sealed, what this device wrote to encrypted rows before it
    /// could seal it (the boot recovery before the key ring is attached, a
    /// key that arrives late), where a key opens now. Returns the rows
    /// written.
    pub fn write_held(&self) -> usize {
        if !self.read(|doc| doc.has_held()) {
            return 0;
        }
        self.mutate(|doc| doc.write_held())
    }

    /// The sealed fields of `kind/id` waiting for a key (see
    /// [`Self::write_held`]).
    pub fn held_fields(&self, kind: &str, id: &str) -> Vec<String> {
        self.read(|doc| doc.held_fields(kind, id))
    }

    /// The sealed fields of `kind/id` this device can't open now (a read
    /// shows their stand-ins).
    pub fn sealed_unopened(&self, kind: &str, id: &str) -> Vec<String> {
        self.read(|doc| doc.sealed_unopened(kind, id))
    }

    /// Report the registry session to the E2E keyring: joins, leaves and the
    /// E2E heads it carries (T2, docs/design/do-cost.md). Replays the current
    /// session immediately so a hook set after join stays accurate.
    pub fn set_e2e_hook(&self, hook: E2eHook) {
        *lock(&self.inner.e2e_hook) = Some(hook);
        self.inner.report_e2e_session();
    }

    /// The devices the registry room last reported seeing (§8.2).
    pub fn registry_clients(&self) -> Option<Vec<cypher_e2e::policy::ClientSeen>> {
        lock(&self.inner.room)
            .as_ref()
            .and_then(|room| room.clients())
    }
}
