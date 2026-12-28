//! The envelope every encrypted object on the Edge is (§4.2), its associated
//! data (§4.3), the checkpoint and frontier plaintexts (§4.4) and sealed
//! registry field values (§4.6).
//!
//! ```text
//! 0  4  magic "CYE1"
//! 4  1  format version 01
//! 5  1  kind: 01 row, 02 checkpoint, 03 frontier, 04 registry field
//!       (05 blob, 06 attachment, 07 presence reserved)
//! 6  1  algorithm 01 = ChaCha20-Poly1305
//! 7  1  flags 00
//! 8  8  key id
//! 16 12 nonce (random)
//! 28 .. ciphertext ‖ 16-byte tag
//! ```
//!
//! `AAD = "cypher-e2e-v1\0" ‖ header ‖ binding(kind)`; the reader builds the
//! binding from what it knows independently of the payload ([`Binding`]).

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use zeroize::Zeroizing;

use crate::Refusal;
use crate::encoding::{b64, put_str, random, unb64};

pub const MAGIC: [u8; 4] = *b"CYE1";
pub const VERSION: u8 = 1;
pub const ALGORITHM_CHACHA20_POLY1305: u8 = 1;
pub const HEADER_LEN: usize = 28;
pub const TAG_LEN: usize = 16;
/// Header plus tag: what an envelope adds to its plaintext.
pub const OVERHEAD: usize = HEADER_LEN + TAG_LEN;
/// The room name prefix bound into rows, checkpoints and frontiers.
pub const ROOM: &str = "e2e1";
/// The prefix of a sealed registry field's value.
pub const FIELD_PREFIX: &str = "e2e1:";
/// A checkpoint's random id, repeated in its frontier (§4.4).
pub const CHECKPOINT_ID_LEN: usize = 16;
/// Seals under one key after which its host re-keys (§4.1): random 96-bit
/// nonces stay safe for 2³² messages.
pub const REKEY_AFTER_SEALS: u64 = 1 << 30;

const AAD_DOMAIN: &[u8] = b"cypher-e2e-v1\0";

/// The 8-byte id of a chat, workspace or store key.
pub type KeyId = [u8; 8];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Row = 1,
    Checkpoint = 2,
    Frontier = 3,
    Field = 4,
    /// Reserved: a tool-output blob, if uploads return (§4.7).
    Blob = 5,
    /// Reserved: an Edge-stored attachment.
    Attachment = 6,
    /// Reserved: presence or stream-preview payloads.
    Presence = 7,
}

impl Kind {
    pub fn from_byte(byte: u8) -> Option<Self> {
        Some(match byte {
            1 => Self::Row,
            2 => Self::Checkpoint,
            3 => Self::Frontier,
            4 => Self::Field,
            5 => Self::Blob,
            6 => Self::Attachment,
            7 => Self::Presence,
            _ => return None,
        })
    }

    pub fn byte(self) -> u8 {
        self as u8
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Row => "row",
            Self::Checkpoint => "checkpoint",
            Self::Frontier => "frontier",
            Self::Field => "field",
            Self::Blob => "blob",
            Self::Attachment => "attachment",
            Self::Presence => "presence",
        }
    }
}

/// A chat (CK), workspace (WK) or memory store key and its id.
#[derive(Clone)]
pub struct ContentKey {
    id: KeyId,
    key: Zeroizing<[u8; 32]>,
}

impl ContentKey {
    pub fn generate() -> Self {
        Self::from_parts(random(), random())
    }

    pub fn from_parts(id: KeyId, key: [u8; 32]) -> Self {
        Self {
            id,
            key: Zeroizing::new(key),
        }
    }

    pub fn id(&self) -> KeyId {
        self.id
    }

    pub(crate) fn bytes(&self) -> &[u8; 32] {
        &self.key
    }

    /// The raw key, for the device's local key cache.
    pub fn secret(&self) -> Zeroizing<[u8; 32]> {
        self.key.clone()
    }
}

impl std::fmt::Debug for ContentKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContentKey")
            .field("id", &crate::encoding::hex(&self.id))
            .finish_non_exhaustive()
    }
}

impl PartialEq for ContentKey {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && *self.key == *other.key
    }
}

/// What an envelope is bound to, as the reader knows it (§4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binding<'a> {
    /// A pushed row: the room it was dialled in and the `row` frame's
    /// `batchId` and `device`.
    Row {
        chat_id: &'a str,
        room: &'a str,
        batch_id: &'a str,
        device: &'a str,
    },
    /// A checkpoint covering rows up to `seq_covered`.
    Checkpoint {
        chat_id: &'a str,
        room: &'a str,
        seq_covered: u64,
    },
    /// The frontier advertised with a checkpoint.
    Frontier {
        chat_id: &'a str,
        room: &'a str,
        seq_covered: u64,
    },
    /// A sealed registry field: the row and the plain field it stands for.
    Field {
        row_kind: &'a str,
        row_id: &'a str,
        field_name: &'a str,
    },
}

impl Binding<'_> {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Row { .. } => Kind::Row,
            Self::Checkpoint { .. } => Kind::Checkpoint,
            Self::Frontier { .. } => Kind::Frontier,
            Self::Field { .. } => Kind::Field,
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match *self {
            Self::Row {
                chat_id,
                room,
                batch_id,
                device,
            } => {
                put_str(&mut out, chat_id);
                put_str(&mut out, room);
                put_str(&mut out, batch_id);
                put_str(&mut out, device);
            }
            Self::Checkpoint {
                chat_id,
                room,
                seq_covered,
            }
            | Self::Frontier {
                chat_id,
                room,
                seq_covered,
            } => {
                put_str(&mut out, chat_id);
                put_str(&mut out, room);
                out.extend_from_slice(&seq_covered.to_be_bytes());
            }
            Self::Field {
                row_kind,
                row_id,
                field_name,
            } => {
                put_str(&mut out, row_kind);
                put_str(&mut out, row_id);
                put_str(&mut out, field_name);
            }
        }
        out
    }
}

/// A parsed, structurally valid header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub kind: Kind,
    pub key_id: KeyId,
    pub nonce: [u8; 12],
}

impl Header {
    /// The structural check every reader (and the Edge's `e2e1` room) runs
    /// before anything else: magic, version, kind, algorithm, flags and the
    /// minimum length. No key is needed.
    pub fn parse(envelope: &[u8]) -> Result<Self, Refusal> {
        if envelope.len() < 4 || envelope[..4] != MAGIC {
            return Err(Refusal::NotEnvelope);
        }
        if envelope.len() < HEADER_LEN {
            return Err(Refusal::Truncated);
        }
        if envelope[4] != VERSION {
            return Err(Refusal::UnknownVersion);
        }
        let kind = Kind::from_byte(envelope[5]).ok_or(Refusal::UnknownKind)?;
        if envelope[6] != ALGORITHM_CHACHA20_POLY1305 {
            return Err(Refusal::UnknownAlgorithm);
        }
        if envelope[7] != 0 {
            return Err(Refusal::UnknownFlags);
        }
        if envelope.len() < OVERHEAD {
            return Err(Refusal::Truncated);
        }
        let mut key_id = [0u8; 8];
        key_id.copy_from_slice(&envelope[8..16]);
        let mut nonce = [0u8; 12];
        nonce.copy_from_slice(&envelope[16..28]);
        Ok(Self {
            kind,
            key_id,
            nonce,
        })
    }

    /// [`Header::parse`] plus the kind the context expects.
    pub fn check(envelope: &[u8], expected: Kind) -> Result<Self, Refusal> {
        let header = Self::parse(envelope)?;
        if header.kind != expected {
            return Err(Refusal::WrongKind);
        }
        Ok(header)
    }

    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[..4].copy_from_slice(&MAGIC);
        out[4] = VERSION;
        out[5] = self.kind.byte();
        out[6] = ALGORITHM_CHACHA20_POLY1305;
        out[7] = 0;
        out[8..16].copy_from_slice(&self.key_id);
        out[16..28].copy_from_slice(&self.nonce);
        out
    }
}

/// The associated data of an envelope with `header` and `binding`.
pub fn aad(header: &[u8], binding: &Binding) -> Vec<u8> {
    let mut out = AAD_DOMAIN.to_vec();
    out.extend_from_slice(&header[..HEADER_LEN]);
    out.extend_from_slice(&binding.bytes());
    out
}

/// Seal `plaintext` under `key` with a fresh random nonce.
pub fn seal(key: &ContentKey, binding: &Binding, plaintext: &[u8]) -> Vec<u8> {
    seal_with_nonce(key, binding, random(), plaintext)
}

/// [`seal`] with a given nonce — the vectors. A nonce must never repeat
/// under one key.
#[doc(hidden)]
pub fn seal_with_nonce(
    key: &ContentKey,
    binding: &Binding,
    nonce: [u8; 12],
    plaintext: &[u8],
) -> Vec<u8> {
    let header = Header {
        kind: binding.kind(),
        key_id: key.id,
        nonce,
    }
    .encode();
    let cipher = ChaCha20Poly1305::new(key.bytes().into());
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad: &aad(&header, binding),
            },
        )
        .expect("ChaCha20-Poly1305 seals any length the Edge accepts");
    let mut out = Vec::with_capacity(HEADER_LEN + sealed.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(&sealed);
    out
}

/// Open an envelope with whichever of `keys` its key id names.
pub fn open<'k>(
    keys: impl IntoIterator<Item = &'k ContentKey>,
    binding: &Binding,
    envelope: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let header = Header::check(envelope, binding.kind())?;
    let key = keys
        .into_iter()
        .find(|key| key.id == header.key_id)
        .ok_or(Refusal::UnknownKey)?;
    let cipher = ChaCha20Poly1305::new(key.bytes().into());
    cipher
        .decrypt(
            Nonce::from_slice(&header.nonce),
            Payload {
                msg: &envelope[HEADER_LEN..],
                aad: &aad(envelope, binding),
            },
        )
        .map_err(|_| Refusal::FailedAuthentication)
}

// ── checkpoints and frontiers (§4.4) ────────────────────────────────────────

/// A fresh random `checkpointId`.
pub fn new_checkpoint_id() -> [u8; CHECKPOINT_ID_LEN] {
    random()
}

/// `checkpointId ‖ u32be(len(frontier)) ‖ frontier ‖ snapshot`.
pub fn checkpoint_plaintext(
    checkpoint_id: &[u8; CHECKPOINT_ID_LEN],
    frontier: &[u8],
    snapshot: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(CHECKPOINT_ID_LEN + 4 + frontier.len() + snapshot.len());
    out.extend_from_slice(checkpoint_id);
    out.extend_from_slice(&(frontier.len() as u32).to_be_bytes());
    out.extend_from_slice(frontier);
    out.extend_from_slice(snapshot);
    out
}

/// `checkpointId ‖ frontier`.
pub fn frontier_plaintext(checkpoint_id: &[u8; CHECKPOINT_ID_LEN], frontier: &[u8]) -> Vec<u8> {
    let mut out = checkpoint_id.to_vec();
    out.extend_from_slice(frontier);
    out
}

/// A decrypted checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointBody<'a> {
    pub checkpoint_id: [u8; CHECKPOINT_ID_LEN],
    pub frontier: &'a [u8],
    pub snapshot: &'a [u8],
}

/// A decrypted frontier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontierBody<'a> {
    pub checkpoint_id: [u8; CHECKPOINT_ID_LEN],
    pub frontier: &'a [u8],
}

pub fn parse_checkpoint(plaintext: &[u8]) -> Result<CheckpointBody<'_>, Refusal> {
    let (id, rest) = plaintext
        .split_first_chunk::<CHECKPOINT_ID_LEN>()
        .ok_or(Refusal::Malformed)?;
    let (len, rest) = rest.split_first_chunk::<4>().ok_or(Refusal::Malformed)?;
    let len = u32::from_be_bytes(*len) as usize;
    if rest.len() < len {
        return Err(Refusal::Malformed);
    }
    let (frontier, snapshot) = rest.split_at(len);
    Ok(CheckpointBody {
        checkpoint_id: *id,
        frontier,
        snapshot,
    })
}

pub fn parse_frontier(plaintext: &[u8]) -> Result<FrontierBody<'_>, Refusal> {
    let (id, frontier) = plaintext
        .split_first_chunk::<CHECKPOINT_ID_LEN>()
        .ok_or(Refusal::Malformed)?;
    Ok(FrontierBody {
        checkpoint_id: *id,
        frontier,
    })
}

/// Whether a downloaded checkpoint belongs to the frontier the `state`
/// frame advertised; a torn pair is dialled again.
pub fn same_checkpoint(
    checkpoint: &CheckpointBody,
    frontier: &FrontierBody,
) -> Result<(), Refusal> {
    if checkpoint.checkpoint_id == frontier.checkpoint_id
        && checkpoint.frontier == frontier.frontier
    {
        Ok(())
    } else {
        Err(Refusal::TornCheckpoint)
    }
}

// ── sealed registry fields (§4.6) ───────────────────────────────────────────

/// `"e2e1:" ‖ base64url(envelope)` of the JSON value the plain field would
/// hold.
pub fn seal_field(
    key: &ContentKey,
    row_kind: &str,
    row_id: &str,
    field_name: &str,
    value: &serde_json::Value,
) -> String {
    seal_field_with_nonce(key, row_kind, row_id, field_name, random(), value)
}

#[doc(hidden)]
pub fn seal_field_with_nonce(
    key: &ContentKey,
    row_kind: &str,
    row_id: &str,
    field_name: &str,
    nonce: [u8; 12],
    value: &serde_json::Value,
) -> String {
    let binding = Binding::Field {
        row_kind,
        row_id,
        field_name,
    };
    let plaintext = serde_json::to_vec(value).expect("JSON values serialize");
    format!(
        "{FIELD_PREFIX}{}",
        b64(&seal_with_nonce(key, &binding, nonce, &plaintext))
    )
}

pub fn open_field<'k>(
    keys: impl IntoIterator<Item = &'k ContentKey>,
    row_kind: &str,
    row_id: &str,
    field_name: &str,
    sealed: &str,
) -> Result<serde_json::Value, Refusal> {
    let envelope = sealed
        .strip_prefix(FIELD_PREFIX)
        .ok_or(Refusal::NotSealed)
        .and_then(|text| unb64(text).map_err(|_| Refusal::NotSealed))?;
    let binding = Binding::Field {
        row_kind,
        row_id,
        field_name,
    };
    let plaintext = open(keys, &binding, &envelope)?;
    serde_json::from_slice(&plaintext).map_err(|_| Refusal::Malformed)
}

/// The UTF-16 units a sealed value of `plaintext_len` JSON bytes takes in a
/// registry op (§4.8), quotes excluded: `ceil(4(n + 44)/3) + 5`.
pub fn sealed_field_units(plaintext_len: usize) -> usize {
    (4 * (plaintext_len + OVERHEAD)).div_ceil(3) + FIELD_PREFIX.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u8) -> ContentKey {
        ContentKey::from_parts([n; 8], [n.wrapping_add(1); 32])
    }

    const ROW: Binding<'static> = Binding::Row {
        chat_id: "chat-1",
        room: ROOM,
        batch_id: "b-1",
        device: "dev-a",
    };

    #[test]
    fn seal_and_open_round_trip_and_bind_everything() {
        let k = key(1);
        let sealed = seal(&k, &ROW, b"loro update");
        assert_eq!(sealed.len(), b"loro update".len() + OVERHEAD);
        assert_eq!(open([&k], &ROW, &sealed).unwrap(), b"loro update");
        // Another device, batch, chat or room.
        for other in [
            Binding::Row {
                chat_id: "chat-2",
                room: ROOM,
                batch_id: "b-1",
                device: "dev-a",
            },
            Binding::Row {
                chat_id: "chat-1",
                room: "chat2",
                batch_id: "b-1",
                device: "dev-a",
            },
            Binding::Row {
                chat_id: "chat-1",
                room: ROOM,
                batch_id: "b-2",
                device: "dev-a",
            },
            Binding::Row {
                chat_id: "chat-1",
                room: ROOM,
                batch_id: "b-1",
                device: "dev-b",
            },
        ] {
            assert_eq!(
                open([&k], &other, &sealed),
                Err(Refusal::FailedAuthentication)
            );
        }
        assert_eq!(open([&key(2)], &ROW, &sealed), Err(Refusal::UnknownKey));
        let impostor = ContentKey::from_parts(k.id(), [9; 32]);
        assert_eq!(
            open([&impostor], &ROW, &sealed),
            Err(Refusal::FailedAuthentication)
        );
        let field = Binding::Field {
            row_kind: "chats",
            row_id: "chat-1",
            field_name: "title",
        };
        assert_eq!(open([&k], &field, &sealed), Err(Refusal::WrongKind));
    }

    #[test]
    fn every_refusal_reason_of_the_header() {
        let k = key(1);
        let sealed = seal(&k, &ROW, b"x");
        let with = |at: usize, byte: u8| {
            let mut bytes = sealed.clone();
            bytes[at] = byte;
            open([&k], &ROW, &bytes)
        };
        assert_eq!(with(0, b'X'), Err(Refusal::NotEnvelope));
        assert_eq!(with(4, 2), Err(Refusal::UnknownVersion));
        assert_eq!(with(5, 9), Err(Refusal::UnknownKind));
        assert_eq!(with(5, 4), Err(Refusal::WrongKind));
        assert_eq!(with(5, 7), Err(Refusal::WrongKind), "reserved kind");
        assert_eq!(with(6, 2), Err(Refusal::UnknownAlgorithm));
        assert_eq!(with(7, 1), Err(Refusal::UnknownFlags));
        assert_eq!(with(8, 0xee), Err(Refusal::UnknownKey));
        assert_eq!(with(16, 0xee), Err(Refusal::FailedAuthentication));
        let last = sealed.len() - 1;
        assert_eq!(
            with(last, sealed[last] ^ 1),
            Err(Refusal::FailedAuthentication)
        );
        assert_eq!(
            open([&k], &ROW, &sealed[..OVERHEAD - 1]),
            Err(Refusal::Truncated)
        );
        assert_eq!(open([&k], &ROW, &sealed[..10]), Err(Refusal::Truncated));
        assert_eq!(open([&k], &ROW, b"CYE"), Err(Refusal::NotEnvelope));
        assert_eq!(open([&k], &ROW, &[]), Err(Refusal::NotEnvelope));
        // A plaintext Loro update starts with its magic "loro".
        assert_eq!(
            open(
                [&k],
                &ROW,
                b"loro\0\0\0\0 a plaintext update, not an envelope"
            ),
            Err(Refusal::NotEnvelope)
        );
        // An empty plaintext is 44 bytes and opens.
        let empty = seal(&k, &ROW, b"");
        assert_eq!(empty.len(), OVERHEAD);
        assert_eq!(open([&k], &ROW, &empty).unwrap(), b"");
    }

    /// Verifies random 96-bit nonces do not repeat across repeated seals.
    /// Runs 10,000 seals by default and the full 1,000,000 when
    /// `CYPHER_STRESS_TESTS=1` is set.
    #[test]
    fn nonces_never_repeat_over_a_million_seals() {
        let count =
            if std::env::var_os("CYPHER_STRESS_TESTS").is_some_and(|v| !v.is_empty() && v != "0") {
                1_000_000
            } else {
                10_000
            };
        let k = key(3);
        let mut seen = std::collections::HashSet::with_capacity(count);
        for _ in 0..count {
            let sealed = seal(&k, &ROW, b"");
            assert!(seen.insert(<[u8; 12]>::try_from(&sealed[16..28]).unwrap()));
        }
    }

    #[test]
    fn checkpoint_and_frontier_pair_by_id_and_frontier() {
        let id = [7u8; 16];
        let checkpoint = checkpoint_plaintext(&id, b"vv", b"snapshot");
        let frontier = frontier_plaintext(&id, b"vv");
        let c = parse_checkpoint(&checkpoint).unwrap();
        let f = parse_frontier(&frontier).unwrap();
        assert_eq!(c.snapshot, b"snapshot");
        assert_eq!(c.frontier, b"vv");
        assert!(same_checkpoint(&c, &f).is_ok());
        let other = frontier_plaintext(&[8u8; 16], b"vv");
        assert_eq!(
            same_checkpoint(&c, &parse_frontier(&other).unwrap()),
            Err(Refusal::TornCheckpoint)
        );
        let moved = frontier_plaintext(&id, b"vw");
        assert_eq!(
            same_checkpoint(&c, &parse_frontier(&moved).unwrap()),
            Err(Refusal::TornCheckpoint)
        );
        assert_eq!(parse_checkpoint(&checkpoint[..19]), Err(Refusal::Malformed));
        let mut long = checkpoint.clone();
        long[16..20].copy_from_slice(&1000u32.to_be_bytes());
        assert_eq!(parse_checkpoint(&long), Err(Refusal::Malformed));
        assert_eq!(parse_frontier(&frontier[..15]), Err(Refusal::Malformed));
    }

    #[test]
    fn sealed_fields_round_trip_any_json_and_measure_as_documented() {
        let k = key(4);
        for value in [
            serde_json::json!("标题"),
            serde_json::json!({"a": [1, null]}),
            serde_json::json!(null),
        ] {
            let sealed = seal_field(&k, "chats", "c", "title", &value);
            assert!(sealed.starts_with(FIELD_PREFIX));
            let n = serde_json::to_vec(&value).unwrap().len();
            assert_eq!(sealed.encode_utf16().count(), sealed_field_units(n));
            assert_eq!(
                open_field([&k], "chats", "c", "title", &sealed).unwrap(),
                value
            );
            assert_eq!(
                open_field([&k], "chats", "c", "lastMessagePreview", &sealed),
                Err(Refusal::FailedAuthentication)
            );
        }
        assert_eq!(
            open_field([&k], "chats", "c", "title", "plain title"),
            Err(Refusal::NotSealed)
        );
        assert_eq!(
            open_field([&k], "chats", "c", "title", "e2e1:***"),
            Err(Refusal::NotSealed)
        );
    }
}
