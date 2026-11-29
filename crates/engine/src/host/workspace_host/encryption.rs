//! The registry side of end-to-end encryption (docs/design/e2e-chats.md §6):
//! the sealer the replica seals and unseals with, the rows' `e2e` fields,
//! and what the room reports about other devices (`state.clients`).

use super::*;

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

    /// Whether `chat_id`'s content lives in its `e2e1` room.
    pub fn chat_encrypted(&self, chat_id: &str) -> bool {
        self.read(|doc| doc.chat_encrypted(chat_id))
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

    /// Called on every chain or key-head report of the registry session.
    pub fn set_e2e_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.inner.e2e_hook) = Some(hook);
    }

    /// The devices the registry room last reported seeing (§8.2).
    pub fn registry_clients(&self) -> Option<Vec<cypher_e2e::policy::ClientSeen>> {
        lock(&self.inner.room)
            .as_ref()
            .and_then(|room| room.clients())
    }
}
