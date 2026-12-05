//! End-to-end encrypted chats as the desktop shows them
//! (docs/design/e2e-chats.md §11): what the lock, the new-session canvas,
//! the chat and workspace menus, Settings → Encryption and Devices and the
//! `DeviceKey` Needs you item say, decided here from the engine's
//! [`EncryptionState`] and each chat's [`EncryptionMark`]. Pure, so the
//! wording and the rules are unit-tested; the views only draw them.
//!
//! Every status mark is neutral ink (the lock is not the accent colour), and
//! each fact is said once: the chat's mark where it is listed, the device's
//! standing on its row, the pending request on the chat it concerns. A chat
//! is marked only when its encryption differs from the account's default
//! ([`EncryptionBadge`], §15 Q15); otherwise its tab's details and Settings →
//! Encryption say what it is.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use cypher_proto::{
    Chat, DeviceKeyState, DeviceKeyStatus, EncryptionBadge, EncryptionMark, EncryptionState,
};

/// What an encrypted chat is (its glyph's tooltip, §11).
pub const ENCRYPTED_TIP: &str =
    "End-to-end encrypted. Cloudflare and the Cypher server can't read this chat.";

/// What a plaintext chat is under an encrypted default (its open lock's
/// tooltip): the same sentence turned, information rather than a warning.
pub const PLAINTEXT_TIP: &str =
    "Not end-to-end encrypted. Cloudflare and the Cypher server can read this chat.";

/// The lock's explanation with who else reads the chat. `host` is the
/// chat's host device.
pub fn lock_explanation(host: &str) -> String {
    format!("{ENCRYPTED_TIP} {host} and the model provider can.")
}

/// The glyph and its tooltip for `mark`, or `None` when the chat carries
/// none. Every surface that lists chats draws this. Pure.
pub fn mark_glyph(mark: EncryptionBadge) -> Option<(&'static str, &'static str)> {
    match mark {
        EncryptionBadge::None => None,
        EncryptionBadge::Encrypted => Some((crate::kit::icons::LOCK, ENCRYPTED_TIP)),
        EncryptionBadge::Plaintext => Some((crate::kit::icons::LOCK_OPEN, PLAINTEXT_TIP)),
    }
}

/// What the chat's tab tells about its encryption (a line of its tooltip,
/// the chat's own details): an encrypted chat always says so, marked or
/// not, since no other place on screen does once the default is
/// encrypted; a plaintext chat only when it differs from the default.
/// `host` is the chat's host device. Pure.
pub fn tab_explanation(chat: &Chat, state: Option<&EncryptionState>, host: &str) -> Option<String> {
    if chat.encrypted() {
        return Some(lock_explanation(host));
    }
    (EncryptionBadge::for_chat(chat, state) == EncryptionBadge::Plaintext)
        .then(|| PLAINTEXT_TIP.to_string())
}

/// The rollout switch lets this device create encrypted content (§8.1:
/// `manual` or `auto`; `off` hides every such button).
pub fn write_path_on(state: &EncryptionState) -> bool {
    matches!(state.switch.as_str(), "manual" | "auto")
}

/// Encryption was set up for the account (an account key is published).
pub fn set_up(state: &EncryptionState) -> bool {
    state.published_version > 0
}

/// The account's signed default says new chats are encrypted.
pub fn policy_encrypted(state: &EncryptionState) -> bool {
    state.default_encrypted()
}

/// Whether `device_id` can host encrypted chats: this device when it holds
/// the key, another one when the engine lists it as able to read.
pub fn can_read(state: &EncryptionState, device_id: &str, local_id: Option<&str>) -> bool {
    if local_id == Some(device_id) {
        return state.key_held;
    }
    state
        .devices
        .iter()
        .any(|d| d.device_id == device_id && d.state == DeviceKeyState::CanRead)
}

/// A device's name for a line about it: its chain name, else what its id
/// says it is (§8.2: "an iPhone" / "a device").
pub fn device_name(device: &DeviceKeyStatus) -> String {
    match device.name.as_deref().map(str::trim) {
        Some(name) if !name.is_empty() => name.to_string(),
        _ if device.device_id.starts_with("ios-") => "An iPhone".into(),
        _ => "A device".into(),
    }
}

/// `state` with each device the chain doesn't name (one outside the device
/// group) named from its registry row, when it has one. Pure.
pub fn with_registry_names(
    state: &EncryptionState,
    registry: &[cypher_proto::Device],
) -> EncryptionState {
    let mut named = state.clone();
    for device in &mut named.devices {
        if device.name.as_deref().is_none_or(|n| n.trim().is_empty())
            && let Some(row) = registry.iter().find(|d| d.id == device.device_id)
        {
            device.name = Some(row.name.clone());
        }
    }
    named
}

fn seen(device: &DeviceKeyStatus, now: DateTime<Utc>) -> Option<String> {
    let at = DateTime::<Utc>::from_timestamp_millis(device.seen_at? as i64)?;
    Some(crate::settings::devices::format_last_seen(Some(at), now))
}

/// One line per device that keeps new chats from being encrypted by
/// default (Settings → Encryption, §8.2). Pure.
pub fn blocker_line(device: &DeviceKeyStatus, now: DateTime<Utc>) -> String {
    let name = device_name(device);
    let seen = seen(device, now);
    match device.state {
        DeviceKeyState::OlderCypher => match seen {
            Some(seen) => format!("{name} runs an older Cypher (seen {seen})"),
            None => format!("{name} runs an older Cypher"),
        },
        DeviceKeyState::NotInGroup => format!("{name} isn't in your device group"),
        DeviceKeyState::WaitingForKey => match seen {
            Some(seen) => format!("{name} hasn't received the key yet (seen {seen})"),
            None => format!("{name} hasn't received the key yet"),
        },
        DeviceKeyState::ReceiveOnly => {
            format!("{name} is receive-only and can't read encrypted chats")
        }
        DeviceKeyState::CanRead => format!("{name} can't read encrypted chats yet"),
    }
}

/// The devices that block the default, in the engine's order.
pub fn blockers(state: &EncryptionState) -> Vec<&DeviceKeyStatus> {
    state.devices.iter().filter(|d| d.blocks_default).collect()
}

/// A device row's key standing (Settings → Devices, §11). `None` while
/// encryption isn't set up: then there is nothing to say.
pub fn key_status_label(state: &EncryptionState, device_id: &str) -> Option<&'static str> {
    if !set_up(state) {
        return None;
    }
    let device = state.devices.iter().find(|d| d.device_id == device_id)?;
    Some(match device.state {
        DeviceKeyState::CanRead => "Reads encrypted chats",
        DeviceKeyState::WaitingForKey => "Waiting for the key",
        DeviceKeyState::ReceiveOnly => "Can't read encrypted chats",
        DeviceKeyState::OlderCypher => "Older Cypher: can't read encrypted chats",
        DeviceKeyState::NotInGroup => "Not in your device group",
    })
}

/// This device may hand the key to a receive-only member (Allow): it holds
/// the key, has full control, and the write path is on.
pub fn can_allow(state: &EncryptionState) -> bool {
    state.member && state.key_held && write_path_on(state)
}

/// Receive-only members waiting for the owner's Allow: Settings → Devices
/// offers it on their row, Needs you lists them unless put off (§3.5).
pub fn awaiting_allow(state: &EncryptionState) -> impl Iterator<Item = &DeviceKeyStatus> {
    state
        .devices
        .iter()
        .filter(|d| d.state == DeviceKeyState::ReceiveOnly && !d.is_self)
}

/// The `DeviceKey` Needs you items: receive-only devices this device may
/// allow, minus the ones the owner put off for now. Pure.
pub fn device_key_needs<'a>(
    state: Option<&'a EncryptionState>,
    put_off: &HashSet<String>,
) -> Vec<&'a DeviceKeyStatus> {
    let Some(state) = state.filter(|s| can_allow(s)) else {
        return Vec::new();
    };
    awaiting_allow(state)
        .filter(|d| !put_off.contains(&d.device_id))
        .collect()
}

/// A `DeviceKey` card's title.
pub fn device_key_title(device: &DeviceKeyStatus) -> String {
    format!("{} can't read encrypted chats", device_name(device))
}

/// What allowing it means, under the title (said once, on the card).
pub const DEVICE_KEY_BODY: &str = "It's receive-only. Allowing it gives it the key, so it can read and host your encrypted chats.";

/// What the new-session canvas shows about the chat it will create, and
/// what `createChat` is told (§10.2, §11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewChatEncryption {
    /// Nothing to say: the engine follows its own rule (inherited
    /// encryption, or a plaintext chat).
    Hidden,
    /// The account's default encrypts it: the lock and "End-to-end
    /// encrypted".
    Encrypted,
    /// The default is plaintext and the write path is on: an "Encrypted"
    /// switch for this chat, `on` as the owner set it.
    Choice { on: bool },
    /// The default encrypts, but the host can't read encrypted chats: the
    /// chat is created plaintext and the canvas says why.
    HostCantRead { host: String },
}

impl NewChatEncryption {
    /// `createChat`'s `encrypted`: what the canvas showed, so a default that
    /// flips between the frame and the send doesn't change the chat.
    pub fn create_param(&self) -> Option<bool> {
        match self {
            Self::Hidden => None,
            Self::Encrypted => Some(true),
            Self::Choice { on } => Some(*on),
            Self::HostCantRead { .. } => Some(false),
        }
    }

    /// The mark of the chat it will create, on the chats' own rule
    /// ([`EncryptionBadge::of`]): `Encrypted` and `HostCantRead` come only
    /// under an encrypted default, `Choice` only under a plaintext one.
    pub fn mark(&self) -> EncryptionBadge {
        match self {
            Self::Hidden => EncryptionBadge::None,
            Self::Encrypted => EncryptionBadge::of(true, Some(true)),
            Self::Choice { on } => EncryptionBadge::of(*on, Some(false)),
            Self::HostCantRead { .. } => EncryptionBadge::of(false, Some(true)),
        }
    }
}

/// The canvas's encryption line for a chat on `host_id` (named
/// `host_name`), with the owner's `choice` on the switch. Pure.
pub fn new_chat_encryption(
    state: Option<&EncryptionState>,
    host_id: &str,
    host_name: &str,
    local_id: Option<&str>,
    choice: Option<bool>,
) -> NewChatEncryption {
    let Some(state) = state.filter(|s| write_path_on(s) && set_up(s)) else {
        return NewChatEncryption::Hidden;
    };
    // This device mints the chat's key; the host must be able to run it.
    let readable = state.key_held && can_read(state, host_id, local_id);
    if policy_encrypted(state) {
        return if readable {
            NewChatEncryption::Encrypted
        } else if !state.key_held {
            NewChatEncryption::HostCantRead {
                host: "This device".into(),
            }
        } else {
            NewChatEncryption::HostCantRead {
                host: host_name.to_string(),
            }
        };
    }
    if readable {
        NewChatEncryption::Choice {
            on: choice.unwrap_or(false),
        }
    } else {
        NewChatEncryption::Hidden
    }
}

/// The canvas line's text: said only when the chat will differ from the
/// account's default (as its mark), and beside the owner's switch. A chat
/// the default encrypts needs no line.
pub fn new_chat_line(mode: &NewChatEncryption) -> Option<String> {
    match mode {
        NewChatEncryption::Hidden | NewChatEncryption::Encrypted => None,
        NewChatEncryption::Choice { on: true } => Some("End-to-end encrypted".into()),
        NewChatEncryption::Choice { on: false } => Some("Not encrypted".into()),
        NewChatEncryption::HostCantRead { host } => Some(format!(
            "Not encrypted. {host} can't read encrypted chats yet."
        )),
    }
}

/// The chat's quiet line under its transcript while encryption is pending
/// (§9.2): conversion runs on the host, so the request waits for it.
pub fn pending_line(chat: &Chat, host_name: &str) -> Option<String> {
    match chat.encryption? {
        EncryptionMark::Requested => Some(format!(
            "Encryption requested. {host_name} encrypts it when it's online."
        )),
        EncryptionMark::Converting => Some("Encrypting\u{2026}".into()),
        EncryptionMark::On | EncryptionMark::Other => None,
    }
}

/// An encrypted chat this device can't open yet: the transcript shows the
/// locked notice instead of an empty page (§11).
pub fn locked_here(chat: &Chat, state: Option<&EncryptionState>) -> bool {
    cypher_proto::chat_locked_here(chat.encrypted(), state)
}

pub const LOCKED_TITLE: &str = "Encrypted";
pub const UNLOCK_ACTION: &str = "Unlock with recovery passphrase";

/// Where this device stands in the device group. `EncryptionState.member`
/// means full control; a receive-only member is in the group too (its own
/// device line says so), so it can check the recovery record and unlock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    FullControl,
    ReceiveOnly,
    Outside,
}

/// This device's [`Standing`]. Pure.
pub fn standing(state: &EncryptionState) -> Standing {
    if state.member {
        return Standing::FullControl;
    }
    match state.devices.iter().find(|d| d.is_self) {
        Some(me) if me.state != DeviceKeyState::NotInGroup => Standing::ReceiveOnly,
        _ => Standing::Outside,
    }
}

/// Why this device has no key yet, under the locked chat's title, and the
/// one step that gets it: a full-control member waits for another device or
/// unlocks with the passphrase; a receive-only member waits for the owner's
/// Allow or unlocks; a device outside the group is paired first (it can't
/// check the recovery record before). Pure.
pub fn locked_body(state: Option<&EncryptionState>) -> (&'static str, LockedAction) {
    match state.map(standing) {
        Some(Standing::FullControl) => (
            "Waiting for one of your devices to share the key.",
            LockedAction::Unlock,
        ),
        Some(Standing::ReceiveOnly) => (RECEIVE_ONLY_LOCKED, LockedAction::Unlock),
        _ => (
            "This device isn't paired with your others yet. Pair it to get the key.",
            LockedAction::Pair,
        ),
    }
}

const RECEIVE_ONLY_LOCKED: &str = "This device is receive-only: a device that holds the key can allow it, or unlock it with your recovery passphrase.";

/// The locked chat's button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockedAction {
    /// "Unlock with recovery passphrase": Settings → Encryption.
    Unlock,
    /// "Pair this device": Settings → Devices.
    Pair,
}

impl LockedAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unlock => UNLOCK_ACTION,
            Self::Pair => "Pair this device",
        }
    }
}

/// What a chat's (or workspace's) menu offers about encryption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    /// "Encrypt this chat…" / "Encrypt this workspace…".
    Encrypt,
    /// The request is still waiting for the host, or the host hasn't
    /// switched the chat yet: "Cancel encryption".
    Cancel,
}

/// The encryption entry of the menu of `chat` (a workspace's own chat for
/// the workspace menu), hosted on `host_id`. A workspace's topics and
/// threads convert with it, so their own menus offer nothing (§9.4). Pure.
pub fn menu_action(
    chat: &Chat,
    state: Option<&EncryptionState>,
    local_id: Option<&str>,
) -> Option<MenuAction> {
    let state = state.filter(|s| write_path_on(s) && set_up(s))?;
    match chat.encryption {
        // Until the switch the host undoes it (§9.3 "Cancel").
        Some(EncryptionMark::Requested | EncryptionMark::Converting) => Some(MenuAction::Cancel),
        Some(_) => None,
        None if can_read(state, &chat.device_id, local_id) => Some(MenuAction::Encrypt),
        None => None,
    }
}

/// What the confirmation is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncryptTarget {
    Chat,
    Workspace,
}

/// The confirmation's title.
pub fn encrypt_title(target: EncryptTarget) -> &'static str {
    match target {
        EncryptTarget::Chat => "Encrypt this chat?",
        EncryptTarget::Workspace => "Encrypt this workspace?",
    }
}

/// The confirmation's one-time explanation, naming each active device that
/// can't read encrypted chats (§9.3 step 1). Pure.
pub fn encrypt_copy(target: EncryptTarget, host: &str, state: Option<&EncryptionState>) -> String {
    let what = match target {
        EncryptTarget::Chat => "Its messages, title and preview",
        EncryptTarget::Workspace => "Its chat, topics, plans and notes",
    };
    let mut copy = format!(
        "{what} will be stored on the server only in encrypted form: Cloudflare and the Cypher server can't read them, your devices and the model provider still can. {host} does the conversion; it can't be undone."
    );
    let older = state.into_iter().flat_map(|s| {
        s.devices
            .iter()
            .filter(|d| d.state == DeviceKeyState::OlderCypher)
    });
    for device in older {
        copy.push_str(&format!(
            " {} runs an older Cypher. It will show this as encrypted and keep its own old copy until it updates.",
            device_name(device)
        ));
    }
    copy
}

/// The confirmation's button.
pub const ENCRYPT_CONFIRM: &str = "Encrypt";

// ── Settings → Encryption ───────────────────────────────────────────────────

/// What Settings → Encryption shows first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// No account key and the server doesn't offer encryption yet.
    Unavailable,
    /// No account key; this device may turn it on (with a passphrase).
    Off,
    /// No account key, and this device can't turn it on (receive-only).
    OffNotMember,
    /// Encryption is on but this device doesn't hold the key.
    Locked,
    /// This device holds the key.
    On,
}

/// The page's stage. Pure.
pub fn stage(state: &EncryptionState) -> Stage {
    match (set_up(state), state.key_held) {
        (_, true) => Stage::On,
        (true, false) => Stage::Locked,
        (false, _) if !write_path_on(state) => Stage::Unavailable,
        (false, _) if !state.member => Stage::OffNotMember,
        (false, _) => Stage::Off,
    }
}

/// The page's status: a short title and what it means for this device,
/// given where it stands in the device group. Pure.
pub fn status_line(stage: Stage, standing: Standing) -> (&'static str, Option<&'static str>) {
    match stage {
        Stage::Unavailable => ("Encryption isn't available on this server yet", None),
        Stage::Off => ("Encryption is off", None),
        Stage::OffNotMember => (
            "Encryption is off",
            Some("Only a device with full control can turn it on."),
        ),
        Stage::Locked if standing == Standing::Outside => (
            "Encryption is on",
            Some(
                "This device isn't paired with your others yet. Pair it in Devices to get the key.",
            ),
        ),
        Stage::Locked if standing == Standing::ReceiveOnly => {
            ("Encryption is on", Some(RECEIVE_ONLY_LOCKED))
        }
        Stage::Locked => (
            "Encryption is on",
            Some(
                "This device doesn't have the key yet: one of your devices shares it, or unlock it with your recovery passphrase.",
            ),
        ),
        Stage::On => ("Encryption is on", Some("This device holds the key.")),
    }
}

/// The page's subtitle: what encryption protects, once.
pub const SUBTITLE: &str = "Encrypted chats are stored on the server only in encrypted form. Cloudflare and the Cypher server can't read them; your devices and the model provider can.";

/// The passphrase's role, said where it is set (option B, §3.7).
pub const PASSPHRASE_ROLE: &str = "If every device you use is lost, the recovery passphrase is the only way back to your encrypted chats. Anyone with a copy of the server's data can try to guess it, so make it long or use a suggested one.";

/// A new passphrase as typed twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassphraseCheck {
    Empty,
    /// Under [`cypher_e2e::recovery::MIN_CHARS`] once normalised.
    TooShort,
    Mismatch,
    Ok,
}

/// Check a new passphrase and its repetition with the engine's own rule
/// (normalised, at least 12 characters). Pure.
pub fn check_new_passphrase(first: &str, second: &str) -> PassphraseCheck {
    if first.trim().is_empty() {
        return PassphraseCheck::Empty;
    }
    if cypher_e2e::recovery::validate(first).is_err() {
        return PassphraseCheck::TooShort;
    }
    if cypher_e2e::recovery::normalize(first) != cypher_e2e::recovery::normalize(second) {
        return PassphraseCheck::Mismatch;
    }
    PassphraseCheck::Ok
}

/// The hint under the fields, when there is one.
pub fn passphrase_hint(check: PassphraseCheck, second: &str) -> Option<&'static str> {
    match check {
        // Once the first is typed out (the second field has text): not
        // while the owner is still typing it.
        PassphraseCheck::TooShort if !second.trim().is_empty() => {
            Some("Use at least 12 characters.")
        }
        PassphraseCheck::Mismatch if !second.trim().is_empty() => {
            Some("The two passphrases don't match.")
        }
        _ => None,
    }
}

/// What the "Encrypt new chats" switch says under it. Pure.
pub fn new_chats_caption(state: &EncryptionState) -> String {
    let blocking = blockers(state).len();
    match (policy_encrypted(state), blocking) {
        (true, 0) => "New chats are encrypted.".into(),
        (true, _) => "New chats are encrypted. Devices below can't read them yet.".into(),
        (false, 0) if state.switch == "auto" && state.missing.is_empty() => {
            "Every device you use can read encrypted chats.".into()
        }
        (false, 0) => "New chats are plaintext unless you encrypt them when you start them.".into(),
        (false, 1) => "One device can't read encrypted chats yet:".into(),
        (false, n) => format!("{n} devices can't read encrypted chats yet:"),
    }
}

#[cfg(test)]
mod tests;
