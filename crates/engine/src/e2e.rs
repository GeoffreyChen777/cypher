//! End-to-end encrypted chats on the engine (docs/design/e2e-chats.md §3–§10):
//! the account key ring ([`keyring`]), what the Edge is asked
//! ([`edge`]), and the glue that makes the rest of the engine unaware of
//! encryption:
//!
//! - [`RegistrySealer`]: the registry replica's key opener and the decision
//!   whether a new row (chat, workspace) starts encrypted.
//! - [`ChatRoomKeys`]: one encrypted chat's keys for its `e2e1` room client.
//! - [`asking_stand_in`]: what the notification event says about an
//!   encrypted chat's open question (§7).
//! - [`rekey_hosted_rows`]: §3.6, after a new account-key version.
//!
//! Plaintext stays on the host: docs, runs, history tools, memory passes and
//! topic summaries read local docs as before; only bytes leaving for the
//! Edge are sealed (rows and checkpoints by the chat client, registry fields
//! by the replica).

pub mod convert;
pub mod edge;
pub mod keyring;

use std::sync::{Arc, Mutex};

use cypher_doc::{RowKeys, Sealer};
use cypher_e2e::{ContentKey, RowE2e, Switch};
use cypher_sync::chat_client::ChatKeys;

pub use convert::{ConvertOptions, Converter, Step};
pub use edge::{E2eEdge, E2eSnapshot, HttpE2eEdge, Swap};
pub use keyring::{Keyring, RegistryE2e, TrustView};

use crate::host::workspace_host::WorkspaceHost;
use crate::util::lock;

/// The engine's encryption service: the key ring, the Edge it talks to,
/// and how conversions pace themselves.
#[derive(Clone)]
pub struct E2e {
    pub keyring: Keyring,
    pub edge: Arc<dyn E2eEdge>,
    pub convert: ConvertOptions,
}

impl std::fmt::Debug for E2e {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("E2e").finish_non_exhaustive()
    }
}

/// The registry replica's [`Sealer`].
pub struct RegistrySealer {
    keyring: Keyring,
}

impl RegistrySealer {
    pub fn new(keyring: Keyring) -> Self {
        Self { keyring }
    }
}

impl Sealer for RegistrySealer {
    fn keys(&self, key_kind: &str, key_id: &str, e2e: &RowE2e) -> RowKeys {
        let (read, write) = self.keyring.row_keys(key_kind, key_id, e2e);
        RowKeys { read, write }
    }

    /// §3.4, §8.1: a row that comes from an encrypted chat or workspace is
    /// encrypted; any other new row is when the write path is on and the
    /// creator asked for it or the signed default says so. Without the
    /// account key a host creates plaintext rows (§10.2).
    fn new_row(
        &self,
        kind: &str,
        id: &str,
        inherited: bool,
        requested: Option<bool>,
    ) -> Option<RowE2e> {
        let encrypt = if inherited {
            true
        } else if self.keyring.switch() == Switch::Off {
            false
        } else {
            match requested {
                Some(choice) => choice,
                None => self.keyring.new_chats_encrypted(),
            }
        };
        if !encrypt {
            return None;
        }
        let minted = self.keyring.mint_row(kind, id);
        if minted.is_none() {
            tracing::warn!(
                kind,
                row = id,
                "e2e: this device holds no account key; the row is created in plaintext"
            );
        }
        minted
    }
}

/// One encrypted chat's keys, cached for the room client (which may ask
/// under its own lock): filled from the chat's registry row and refreshed
/// on demand.
pub struct ChatRoomKeys {
    chat_id: String,
    keyring: Keyring,
    workspace: WorkspaceHost,
    cache: Mutex<(Vec<ContentKey>, Option<ContentKey>)>,
}

impl ChatRoomKeys {
    pub fn new(chat_id: &str, keyring: Keyring, workspace: WorkspaceHost) -> Arc<Self> {
        let keys = Arc::new(Self {
            chat_id: chat_id.to_string(),
            keyring,
            workspace,
            cache: Mutex::new((Vec::new(), None)),
        });
        keys.load();
        keys
    }

    fn load(&self) {
        // A chat's keys are on its `chats` row, a memory store's on its
        // `memoryStores` row (§9.5).
        // The keys of the row that owns the doc: a chat's own, a memory
        // store's for the store and its archive.
        let opened = self
            .workspace
            .doc_e2e(&self.chat_id)
            .map(|key| self.keyring.row_keys(key.kind, &key.id, &key.e2e))
            .unwrap_or_default();
        *lock(&self.cache) = opened;
    }

    pub fn is_empty(&self) -> bool {
        lock(&self.cache).0.is_empty()
    }
}

impl ChatKeys for ChatRoomKeys {
    fn write_key(&self) -> Option<ContentKey> {
        lock(&self.cache).1.clone()
    }
    fn read_keys(&self) -> Vec<ContentKey> {
        lock(&self.cache).0.clone()
    }
    fn refresh(&self) {
        self.load();
    }
}

/// The open question as a notification event carries it
/// (docs/design/e2e-chats.md §7): ids, times, and pure non-text permission
/// and tone enums (`requestId`, `askedAt`, `fromChatId`, `permission`,
/// `tone`). Free-text fields (`askedBy`, `goal.objective`, `goal.reason`)
/// stay on the host; a blocked goal is identified solely by its `goal:`
/// `requestId` prefix.
pub fn asking_stand_in(asking: &cypher_proto::SessionAsk) -> cypher_proto::SessionAsk {
    cypher_proto::SessionAsk {
        request_id: asking.request_id.clone(),
        asked_at: asking.asked_at,
        permission: asking.permission,
        tone: asking.tone,
        asked_by: None,
        from_chat_id: asking.from_chat_id.clone(),
        goal: None,
    }
}

/// §3.6: give every encrypted row this device hosts a key under the newest
/// account-key version (writers switch as soon as they see it). Returns how
/// many rows were re-keyed.
pub fn rekey_hosted_rows(workspace: &WorkspaceHost, keyring: &Keyring) -> usize {
    let rows = workspace.hosted_encrypted_rows();
    let mut count = 0;
    for (kind, id, e2e) in rows {
        if let Some(next) = keyring.rekey_row(&kind, &id, &e2e)
            && workspace.set_row_e2e(&kind, &id, &next)
        {
            count += 1;
        }
    }
    if count > 0 {
        tracing::info!(count, "e2e: re-keyed hosted rows under the new account key");
    }
    count
}
