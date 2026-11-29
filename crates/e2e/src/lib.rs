//! cypher-e2e — the crypto core of end-to-end encrypted chats
//! (docs/design/e2e-chats.md §3, §4, §6.1–6.2, §8.2). A library only: the
//! engine, the sync clients and the Edge call it (steps 3–4 of the plan).
//!
//! - [`keys`]: the account key (AK) and its signed records, the key ring
//!   (each version carries the previous one), HPKE envelopes sealing an AK
//!   version to a trust-group member's X25519 chain key or to the recovery
//!   key, verification against the trust chain ([`ChainState`]), handing the
//!   key to newly paired members and rotating it when a member is removed.
//! - [`recovery`]: the passphrase (normalisation, Argon2id) → the recovery
//!   X25519 key pair, and its signed record.
//! - [`wrap`]: chat, workspace and store keys wrapped under an AK version,
//!   and the `e2e` field of the rows that carry them.
//! - [`envelope`]: the 28-byte header, the associated data and the
//!   ChaCha20-Poly1305 seal/open of every encrypted object (rows,
//!   checkpoints, frontiers, registry fields), with the reasons a reader
//!   refuses one.
//! - [`fields`]: which registry fields are sealed and the plaintext stand-in
//!   each keeps, the §6.2 rule for plain writes from shipped clients.
//! - [`policy`]: the account's signed default for new chats and the rule
//!   deciding when every active device can read encrypted chats.
//!
//! Every format is shared with the iOS client (Swift) and, for headers and
//! record shapes, the Edge (TypeScript) through
//! `protocol/vectors/e2e-keys-v1.json` and `protocol/vectors/e2e-rows-v1.json`
//! (protocol/README.md).

#![forbid(unsafe_code)]

mod encoding;
pub mod envelope;
pub mod fields;
pub mod keys;
pub mod policy;
pub mod recovery;
pub mod wrap;

pub use envelope::{Binding, ContentKey, Header, KeyId, Kind};
pub use keys::{
    AccountKey, AkRecord, AkRecords, ChainState, KeyEnvelope, KeyRing, RECOVERY, Recipient,
    Rotation,
};
pub use policy::{NewChats, PolicyRecord, Readiness, Switch};
pub use recovery::{KdfParams, RecoveryKey, RecoveryRecord};
pub use wrap::{RowE2e, RowKey, RowState};

/// Why a reader refused something. [`Refusal::reason`] is the stable name
/// the vectors and the other implementations use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum Refusal {
    // ── envelopes (§4.2) ──
    #[error("not an envelope")]
    NotEnvelope,
    #[error("envelope truncated")]
    Truncated,
    #[error("unknown envelope version")]
    UnknownVersion,
    #[error("unknown envelope kind")]
    UnknownKind,
    #[error("unknown envelope algorithm")]
    UnknownAlgorithm,
    #[error("unknown envelope flags")]
    UnknownFlags,
    #[error("envelope of another kind")]
    WrongKind,
    #[error("unknown key id")]
    UnknownKey,
    #[error("failed authentication")]
    FailedAuthentication,
    #[error("not a sealed field value")]
    NotSealed,
    #[error("checkpoint and frontier don't belong together")]
    TornCheckpoint,
    #[error("malformed")]
    Malformed,
    // ── key records (§3) ──
    #[error("unsupported record format")]
    UnsupportedFormat,
    #[error("bad signature")]
    BadSignature,
    #[error("the record names a trust chain longer than this device's")]
    ChainBehind,
    #[error("signed by a device that wasn't a full-control member")]
    SignerNotMember,
    #[error("signed by a receive-only member")]
    SignerReceiveOnly,
    #[error("the key doesn't match its record's commitment")]
    CommitMismatch,
    #[error("sealed to another key")]
    WrongRecipient,
    #[error("the envelope doesn't open")]
    EnvelopeOpenFailed,
    #[error("no envelope for this device")]
    NoEnvelope,
    #[error("the account key versions have a gap")]
    RingGap,
    #[error("account key version not held")]
    UnknownAccountKey,
    // ── recovery (§3.7) ──
    #[error("that passphrase doesn't open the keys")]
    WrongPassphrase,
    #[error("the passphrase is too short")]
    PassphraseTooShort,
    #[error("unsupported key derivation parameters")]
    BadKdfParams,
}

impl Refusal {
    pub fn reason(self) -> &'static str {
        match self {
            Self::NotEnvelope => "not_envelope",
            Self::Truncated => "truncated",
            Self::UnknownVersion => "unknown_version",
            Self::UnknownKind => "unknown_kind",
            Self::UnknownAlgorithm => "unknown_algorithm",
            Self::UnknownFlags => "unknown_flags",
            Self::WrongKind => "wrong_kind",
            Self::UnknownKey => "unknown_key",
            Self::FailedAuthentication => "failed_authentication",
            Self::NotSealed => "not_sealed",
            Self::TornCheckpoint => "torn_checkpoint",
            Self::Malformed => "malformed",
            Self::UnsupportedFormat => "unsupported_format",
            Self::BadSignature => "bad_signature",
            Self::ChainBehind => "chain_behind",
            Self::SignerNotMember => "signer_not_member",
            Self::SignerReceiveOnly => "signer_receive_only",
            Self::CommitMismatch => "commit_mismatch",
            Self::WrongRecipient => "wrong_recipient",
            Self::EnvelopeOpenFailed => "envelope_open_failed",
            Self::NoEnvelope => "no_envelope",
            Self::RingGap => "ring_gap",
            Self::UnknownAccountKey => "unknown_account_key",
            Self::WrongPassphrase => "wrong_passphrase",
            Self::PassphraseTooShort => "passphrase_too_short",
            Self::BadKdfParams => "bad_kdf_params",
        }
    }
}

/// The format version every record and row field of this design carries
/// (`"v": 1`).
pub const FORMAT: u32 = 1;
