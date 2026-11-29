//! The account's default for new chats (§3.10) and the readiness rule that
//! decides when it may become `encrypted` on its own (§8.2).
//!
//! The Worker var `E2E_NEW_CHATS` ([`Switch`]) only decides what clients
//! offer. What new chats are is the signed [`PolicyRecord`], which the Edge
//! can't forge; a device keeps the highest `rev` it has seen, so hiding the
//! record or flipping the var can't quietly turn encryption off.

use cypher_trust::{DeviceKeys, TrustChain};
use serde::{Deserialize, Serialize};

use crate::encoding::{hex_bytes, put_str};
use crate::keys::{ChainState, KeyEnvelope};
use crate::{FORMAT, Refusal};

const POL_DOMAIN: &[u8] = b"cypher-e2e-pol-v1\0";

/// The registry `hello` capability of clients that read encrypted chats.
pub const CAP_E2E: &str = "e2e1";
/// A device is active if it said hello within this window.
pub const ACTIVE_MS: u64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NewChats {
    Encrypted,
    Plain,
}

impl NewChats {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Encrypted => "encrypted",
            Self::Plain => "plain",
        }
    }
}

/// The signed default (`e2e_policy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyRecord {
    pub v: u32,
    pub rev: u32,
    pub new_chats: NewChats,
    pub since: u64,
    pub by: String,
    pub at: u64,
    #[serde(with = "hex_bytes")]
    pub sig: [u8; 64],
}

impl PolicyRecord {
    /// `"cypher-e2e-pol-v1\0" ‖ u32be(rev) ‖ lp(newChats) ‖ u64be(since) ‖
    /// lp(by) ‖ u64be(at)`.
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut out = POL_DOMAIN.to_vec();
        out.extend_from_slice(&self.rev.to_be_bytes());
        put_str(&mut out, self.new_chats.as_str());
        out.extend_from_slice(&self.since.to_be_bytes());
        put_str(&mut out, &self.by);
        out.extend_from_slice(&self.at.to_be_bytes());
        out
    }

    pub fn create(signer: &DeviceKeys, rev: u32, new_chats: NewChats, since: u64, at: u64) -> Self {
        let mut record = Self {
            v: FORMAT,
            rev,
            new_chats,
            since,
            by: signer.device_id.clone(),
            at,
            sig: [0; 64],
        };
        record.sig = signer
            .sign_e2e(&record.signing_bytes())
            .expect("policy signing bytes carry the e2e prefix");
        record
    }

    /// The same content with `rev + 1`, once the signer left full control.
    pub fn resign(&self, signer: &DeviceKeys, at: u64) -> Self {
        Self::create(signer, self.rev + 1, self.new_chats, self.since, at)
    }

    /// Signed by a current full-control member.
    pub fn verify(&self, chain: &ChainState) -> Result<(), Refusal> {
        if self.v != FORMAT {
            return Err(Refusal::UnsupportedFormat);
        }
        chain.verify_current_signer(&self.by, &self.signing_bytes(), &self.sig)
    }
}

/// The record to keep: the higher `rev` of what this device holds and what
/// the Edge served (both verified). An absent or older record never
/// replaces a newer one.
pub fn newest(held: Option<PolicyRecord>, fetched: Option<PolicyRecord>) -> Option<PolicyRecord> {
    match (held, fetched) {
        (Some(held), Some(fetched)) if fetched.rev > held.rev => Some(fetched),
        (Some(held), _) => Some(held),
        (None, fetched) => fetched,
    }
}

/// The downgrade check (§3.10): a chat created after the account went
/// encrypted, or one this device has seen encrypted, that now has no `e2e`
/// field is suspect until its host confirms it over Noise.
pub fn downgrade_suspect(
    policy: Option<&PolicyRecord>,
    chat_created_at: u64,
    chat_has_e2e: bool,
    seen_encrypted: bool,
) -> bool {
    if chat_has_e2e {
        return false;
    }
    seen_encrypted
        || policy.is_some_and(|policy| {
            policy.new_chats == NewChats::Encrypted && chat_created_at > policy.since
        })
}

/// The Worker var `E2E_NEW_CHATS`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Switch {
    #[default]
    Off,
    Manual,
    Auto,
}

impl Switch {
    /// Anything unknown reads as `off`.
    pub fn parse(value: &str) -> Self {
        match value {
            "manual" => Self::Manual,
            "auto" => Self::Auto,
            _ => Self::Off,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Manual => "manual",
            Self::Auto => "auto",
        }
    }
}

/// One device the RegistryRoom saw say hello (`state.clients`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientSeen {
    pub device: String,
    pub at: u64,
    #[serde(default)]
    pub caps: Vec<String>,
}

/// A chain member as the rule needs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub id: String,
    #[serde(with = "hex_bytes")]
    pub dh_pub: [u8; 32],
    #[serde(default)]
    pub receive_only: bool,
}

/// An envelope as the rule needs it (verified ones only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Holder {
    pub to: String,
    #[serde(with = "hex_bytes")]
    pub to_key: [u8; 32],
    pub version: u32,
}

/// What the readiness rule reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessInput {
    pub switch: Switch,
    /// The newest AK version, if one exists.
    pub newest_version: Option<u32>,
    pub recovery: bool,
    pub members: Vec<Member>,
    /// Device ids the chain removed.
    pub removed: Vec<String>,
    pub envelopes: Vec<Holder>,
    pub clients: Vec<ClientSeen>,
    pub now: u64,
}

impl ReadinessInput {
    /// The input from a verified chain and verified envelopes.
    pub fn from_chain(
        switch: Switch,
        chain: &TrustChain,
        newest_version: Option<u32>,
        recovery: bool,
        envelopes: &[KeyEnvelope],
        clients: Vec<ClientSeen>,
        now: u64,
    ) -> Self {
        let members: Vec<Member> = chain
            .members()
            .map(|member| Member {
                id: member.id.clone(),
                dh_pub: member.dh_pub,
                receive_only: chain.is_receive_only(&member.id),
            })
            .collect();
        let mut removed: Vec<String> = clients
            .iter()
            .map(|client| client.device.clone())
            .filter(|id| chain.is_removed(id))
            .collect();
        removed.dedup();
        Self {
            switch,
            newest_version,
            recovery,
            members,
            removed,
            envelopes: envelopes
                .iter()
                .map(|envelope| Holder {
                    to: envelope.to.clone(),
                    to_key: envelope.to_key,
                    version: envelope.version,
                })
                .collect(),
            clients,
            now,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Missing {
    /// `E2E_NEW_CHATS` isn't `auto`.
    SwitchNotAuto,
    NoAccountKey,
    NoRecovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BlockReason {
    /// It didn't declare `e2e1`: "‹device› runs an older Cypher".
    OlderCypher,
    /// Not a member: "‹device› isn't in your device group".
    NotInGroup,
    /// A full-control member without an envelope for the newest version:
    /// "‹device› hasn't received the key yet".
    NoKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Blocker {
    pub device: String,
    pub reason: BlockReason,
    pub seen_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Readiness {
    pub ready: bool,
    pub missing: Vec<Missing>,
    /// One per active device that can't read encrypted chats, in device id
    /// order.
    pub blockers: Vec<Blocker>,
}

/// §8.2: ready when the switch is `auto`, an AK and a recovery record
/// exist, and every active device can read: it declared `e2e1`, is a chain
/// member and holds an envelope for the newest version. Receive-only
/// members the owner hasn't allowed and removed devices don't count.
pub fn readiness(input: &ReadinessInput) -> Readiness {
    let mut missing = Vec::new();
    if input.switch != Switch::Auto {
        missing.push(Missing::SwitchNotAuto);
    }
    if input.newest_version.is_none() {
        missing.push(Missing::NoAccountKey);
    }
    if !input.recovery {
        missing.push(Missing::NoRecovery);
    }
    let mut clients: Vec<&ClientSeen> = input
        .clients
        .iter()
        .filter(|client| input.now.saturating_sub(client.at) <= ACTIVE_MS)
        .collect();
    clients.sort_by(|a, b| a.device.cmp(&b.device).then(b.at.cmp(&a.at)));
    clients.dedup_by(|a, b| a.device == b.device);
    let holds = |member: &Member| {
        input.newest_version.is_some_and(|version| {
            input.envelopes.iter().any(|envelope| {
                envelope.version == version
                    && envelope.to == member.id
                    && envelope.to_key == member.dh_pub
            })
        })
    };
    let mut blockers = Vec::new();
    for client in clients {
        let member = input.members.iter().find(|m| m.id == client.device);
        let reason = match member {
            None if input.removed.contains(&client.device) => continue,
            Some(member) if member.receive_only && !holds(member) => continue,
            _ if !client.caps.iter().any(|cap| cap == CAP_E2E) => BlockReason::OlderCypher,
            None => BlockReason::NotInGroup,
            Some(member) if !holds(member) => BlockReason::NoKey,
            Some(_) => continue,
        };
        blockers.push(Blocker {
            device: client.device.clone(),
            reason,
            seen_at: client.at,
        });
    }
    Readiness {
        ready: missing.is_empty() && blockers.is_empty(),
        missing,
        blockers,
    }
}

/// Whether a full-control desktop should write `newChats: encrypted` now:
/// readiness holds and no policy record exists (one the owner switched back
/// to `plain` stays).
pub fn auto_policy_due(readiness: &Readiness, policy: Option<&PolicyRecord>) -> bool {
    readiness.ready && policy.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_higher_rev_wins_and_absence_changes_nothing() {
        let a = DeviceKeys::generate("a");
        let on = PolicyRecord::create(&a, 1, NewChats::Encrypted, 10, 10);
        let off = PolicyRecord::create(&a, 2, NewChats::Plain, 10, 20);
        assert_eq!(newest(Some(on.clone()), None), Some(on.clone()));
        assert_eq!(
            newest(Some(off.clone()), Some(on.clone())),
            Some(off.clone())
        );
        assert_eq!(newest(Some(on.clone()), Some(off.clone())), Some(off));
        assert_eq!(newest(None, Some(on.clone())), Some(on.clone()));
        assert!(downgrade_suspect(Some(&on), 11, false, false));
        assert!(!downgrade_suspect(Some(&on), 9, false, false));
        assert!(!downgrade_suspect(Some(&on), 11, true, false));
        assert!(downgrade_suspect(None, 0, false, true));
    }

    #[test]
    fn a_removed_signer_can_no_longer_sign_a_policy() {
        let a = DeviceKeys::generate("a");
        let b = DeviceKeys::generate("b");
        let mut chain = TrustChain::genesis(&a, "A", 1).unwrap();
        chain
            .append(chain.propose_add(&a, b.public("B"), 2).unwrap())
            .unwrap();
        let by_b = PolicyRecord::create(&b, 1, NewChats::Plain, 1, 3);
        by_b.verify(&ChainState::new(&chain)).unwrap();
        chain
            .append(chain.propose_remove(&a, "b", 4).unwrap())
            .unwrap();
        let state = ChainState::new(&chain);
        assert_eq!(by_b.verify(&state), Err(Refusal::SignerNotMember));
        by_b.resign(&a, 5).verify(&state).unwrap();
        let mut tampered = by_b.resign(&a, 5);
        tampered.new_chats = NewChats::Encrypted;
        assert_eq!(tampered.verify(&state), Err(Refusal::BadSignature));
    }
}
