//! End-to-end encryption as clients see it (docs/design/e2e-chats.md §11):
//! the answers of `GetEncryptionState` / `GetChatEncryption` and the
//! parameters of the encryption RPCs. Every call is answered by the engine
//! that holds the keys; relayed calls only over a Noise session.

use serde::{Deserialize, Serialize};

/// Stable error prefix returned over a plaintext relay link when a forwarded
/// call names end-to-end encrypted chat or workspace content
/// (docs/design/e2e-chats.md §10.3).
pub const E2E_REQUIRES_PAIRED: &str = "e2e_requires_paired";

/// `GetEncryptionState` (and the answer of every encryption mutation).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EncryptionState {
    /// The Worker var `E2E_NEW_CHATS`: `off`, `manual` or `auto`. `off`
    /// hides every button that creates encrypted content; reading and
    /// writing chats that are already encrypted always works.
    pub switch: String,
    /// This device is a full-control member of the device group (it can set
    /// up, rotate and hand out keys).
    pub member: bool,
    /// This device holds the account key: it can read and host encrypted
    /// chats.
    pub key_held: bool,
    /// The newest account-key version this device holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_version: Option<u32>,
    /// The newest version published in the TrustRoom (0 = encryption was
    /// never set up). Display only: it counts records this device can't
    /// verify (it may be outside the device group), so nothing trusts it.
    pub published_version: u32,
    /// A recovery passphrase is set.
    pub recovery_set: bool,
    /// New chats this device creates are encrypted.
    pub new_chats_encrypted: bool,
    /// The account's signed default, if one was written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<EncryptionPolicy>,
    /// Every active device can read encrypted chats (§8.2; only computed
    /// under `auto`, else false).
    pub ready: bool,
    /// What readiness lacks beyond devices: `switchNotAuto`,
    /// `noAccountKey`, `noRecovery`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
    /// One line per device (Settings → Devices and the readiness list).
    #[serde(default)]
    pub devices: Vec<DeviceKeyStatus>,
    /// The key records were read and checked at least once.
    pub synced: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl EncryptionState {
    /// The account's default for new chats is encrypted: its signed policy
    /// record says `newChats: "encrypted"` (§3.10). The record decides, not
    /// the rollout switch or whether this device holds the key: it is the
    /// account's default, the same on every device.
    pub fn default_encrypted(&self) -> bool {
        self.policy
            .as_ref()
            .is_some_and(|p| p.new_chats == "encrypted")
    }
}

/// The mark a chat carries for its encryption where chats are listed: the
/// sidebar row, the tab, the workspace picker, and the new-session canvas
/// for the chat it will create (docs/design/e2e-chats.md §11, §15 Q15).
/// A chat is marked only when its encryption differs from the account's
/// default: under a plaintext default the encrypted ones carry the lock,
/// under an encrypted default the plaintext ones carry the open lock; a
/// chat that matches the default carries nothing. Pinned by
/// `protocol/vectors/encryption-marks-v1.json` (`mark`).
///
/// Not this mark: the lock of an encrypted chat this device has no key for
/// yet ([`chat_locked_here`]), which the chat's own page shows whatever the
/// default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EncryptionBadge {
    /// Matches the default (or the default isn't known yet): no mark.
    None,
    /// Encrypted under a plaintext default: the lock.
    Encrypted,
    /// Plaintext under an encrypted default: the open lock, "not
    /// encrypted, the server can read this one".
    Plaintext,
}

impl EncryptionBadge {
    /// The mark of a chat that is (`chat_encrypted`) or isn't encrypted,
    /// under the account's default `default_encrypted` (`None`: not known
    /// yet, so nothing is marked rather than a mark that may vanish). Pure.
    pub fn of(chat_encrypted: bool, default_encrypted: Option<bool>) -> Self {
        match (chat_encrypted, default_encrypted) {
            (true, Some(false)) => Self::Encrypted,
            (false, Some(true)) => Self::Plaintext,
            _ => Self::None,
        }
    }

    /// The mark of `chat` under this device's encryption `state` (`None`
    /// until `WatchEncryptionState`'s first frame lands). Pure.
    pub fn for_chat(chat: &crate::Chat, state: Option<&EncryptionState>) -> Self {
        Self::of(
            chat.encrypted(),
            state.map(EncryptionState::default_encrypted),
        )
    }
}

/// An encrypted chat this device can't open yet: it has read the key
/// records and holds no key. Its page shows the locked notice (§11) under
/// either default. Pinned by `encryption-marks-v1.json` (`locked`). Pure.
pub fn chat_locked_here(chat_encrypted: bool, state: Option<&EncryptionState>) -> bool {
    chat_encrypted && state.is_some_and(|s| s.synced && !s.key_held)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EncryptionPolicy {
    /// `encrypted` or `plain`.
    pub new_chats: String,
    /// When it took effect (epoch ms).
    pub since: u64,
    pub rev: u32,
}

/// A device's standing for encrypted chats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeviceKeyState {
    /// Holds an envelope for the newest key version.
    CanRead,
    /// A full-control member without one yet: "hasn't received the key yet".
    WaitingForKey,
    /// A receive-only member the owner hasn't allowed: "‹name› can't read
    /// encrypted chats. Allow?" ([`AllowDeviceKeyRequest`]).
    ReceiveOnly,
    /// Seen by the registry without the `e2e1` capability: "runs an older
    /// Cypher".
    OlderCypher,
    /// Seen by the registry but not in the device group.
    NotInGroup,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceKeyStatus {
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub state: DeviceKeyState,
    /// Last registry hello (epoch ms), when the room reported one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_at: Option<u64>,
    /// This device blocks the encrypted-by-default switch (§8.2).
    #[serde(default)]
    pub blocks_default: bool,
    pub is_self: bool,
}

/// `GetChatEncryption {chatId}`: answered by the chat's host, which a
/// device asks over Noise to confirm a chat it suspects (§3.10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatEncryption {
    pub chat_id: String,
    /// The chat's content lives in its `e2e1` room.
    pub encrypted: bool,
    /// `on` or `converting`, when the row has an `e2e` field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// When it became encrypted (epoch ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    /// The answering device holds a key that opens it.
    pub readable: bool,
    /// The answering device hosts the chat.
    pub hosted_here: bool,
    /// Rows of the chat's `e2e1` room the answering device skipped because
    /// they didn't open (§11: "Some messages couldn't be verified and aren't
    /// shown"), since it opened the chat. 0 when none, or when the chat
    /// isn't open there.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unreadable_rows: u64,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

/// `SetUpEncryption`, `UnlockEncryption`, `ChangeRecoveryPassphrase`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EncryptionPassphrase {
    pub passphrase: String,
}

/// `AllowDeviceKey`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllowDeviceKeyRequest {
    pub device_id: String,
}

/// `SetNewChatsEncrypted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewChatsEncryptedRequest {
    pub encrypted: bool,
}

/// `GetChatEncryption`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatEncryptionRequest {
    pub chat_id: String,
}
