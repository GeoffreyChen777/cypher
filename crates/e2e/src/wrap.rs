//! Keys wrapped under an account-key version (§4.5), and the `e2e` field of
//! the `chats`, `bots` and `memoryStores` rows that carries them (§3.4).
//!
//! `wrap = nonce (12) ‖ ChaCha20-Poly1305(AK v, nonce, key, aad)`, 60 bytes:
//!
//! | Wrap | AAD |
//! |---|---|
//! | a row's key | `"cypher-e2e-ck-v1\0" ‖ lp(rowKind) ‖ lp(rowId) ‖ keyId ‖ u32be(ak)` |
//! | the ring: AK v(n−1) in AK v(n)'s record | `"cypher-e2e-ring-v1\0" ‖ u32be(n)` |

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::encoding::{b64_bytes, hex_bytes, put_str, random};
use crate::envelope::{ContentKey, KeyId};
use crate::keys::{AccountKey, KeyRing};
use crate::{FORMAT, Refusal};

pub const WRAP_LEN: usize = 60;

const CK_DOMAIN: &[u8] = b"cypher-e2e-ck-v1\0";
const RING_DOMAIN: &[u8] = b"cypher-e2e-ring-v1\0";

fn key_aad(row_kind: &str, row_id: &str, key_id: &KeyId, ak_version: u32) -> Vec<u8> {
    let mut out = CK_DOMAIN.to_vec();
    put_str(&mut out, row_kind);
    put_str(&mut out, row_id);
    out.extend_from_slice(key_id);
    out.extend_from_slice(&ak_version.to_be_bytes());
    out
}

fn ring_aad(newer_version: u32) -> Vec<u8> {
    let mut out = RING_DOMAIN.to_vec();
    out.extend_from_slice(&newer_version.to_be_bytes());
    out
}

fn seal32(key: &[u8; 32], nonce: [u8; 12], plaintext: &[u8; 32], aad: &[u8]) -> [u8; WRAP_LEN] {
    let sealed = ChaCha20Poly1305::new(key.into())
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .expect("a 32-byte key seals");
    let mut out = [0u8; WRAP_LEN];
    out[..12].copy_from_slice(&nonce);
    out[12..].copy_from_slice(&sealed);
    out
}

fn open32(
    key: &[u8; 32],
    wrap: &[u8; WRAP_LEN],
    aad: &[u8],
) -> Result<Zeroizing<[u8; 32]>, Refusal> {
    let plaintext = Zeroizing::new(
        ChaCha20Poly1305::new(key.into())
            .decrypt(
                Nonce::from_slice(&wrap[..12]),
                Payload {
                    msg: &wrap[12..],
                    aad,
                },
            )
            .map_err(|_| Refusal::FailedAuthentication)?,
    );
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&plaintext);
    Ok(out)
}

/// Wrap a row's key under `ak`.
pub fn wrap_key(ak: &AccountKey, row_kind: &str, row_id: &str, key: &ContentKey) -> [u8; WRAP_LEN] {
    wrap_key_with_nonce(ak, row_kind, row_id, key, random())
}

#[doc(hidden)]
pub fn wrap_key_with_nonce(
    ak: &AccountKey,
    row_kind: &str,
    row_id: &str,
    key: &ContentKey,
    nonce: [u8; 12],
) -> [u8; WRAP_LEN] {
    seal32(
        ak.bytes(),
        nonce,
        key.bytes(),
        &key_aad(row_kind, row_id, &key.id(), ak.version()),
    )
}

pub fn unwrap_key(
    ak: &AccountKey,
    row_kind: &str,
    row_id: &str,
    key_id: KeyId,
    wrap: &[u8; WRAP_LEN],
) -> Result<ContentKey, Refusal> {
    let key = open32(
        ak.bytes(),
        wrap,
        &key_aad(row_kind, row_id, &key_id, ak.version()),
    )?;
    Ok(ContentKey::from_parts(key_id, *key))
}

/// AK v(n−1) wrapped under AK v(n): the `prev` of v(n)'s record.
pub(crate) fn wrap_ring(newer: &AccountKey, older: &AccountKey, nonce: [u8; 12]) -> [u8; WRAP_LEN] {
    seal32(
        newer.bytes(),
        nonce,
        older.bytes(),
        &ring_aad(newer.version()),
    )
}

pub(crate) fn unwrap_ring(
    newer: &AccountKey,
    wrap: &[u8; WRAP_LEN],
) -> Result<AccountKey, Refusal> {
    let version = newer.version().checked_sub(1).ok_or(Refusal::Malformed)?;
    let older = open32(newer.bytes(), wrap, &ring_aad(newer.version()))?;
    Ok(AccountKey::from_bytes(version, *older))
}

// ── the rows' `e2e` field ───────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RowState {
    /// Content lives in `e2e1/{id}`, sealed.
    On,
    /// The host is converting the chat (§9); writes still go to chat2.
    Converting,
}

/// One key of a row, wrapped under AK version `ak`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowKey {
    #[serde(with = "hex_bytes")]
    pub id: KeyId,
    pub ak: u32,
    #[serde(with = "b64_bytes")]
    pub wrap: [u8; WRAP_LEN],
}

/// The `e2e` field of a `chats`, `bots` or `memoryStores` row. `keys` is
/// append-only and the last entry is the one to write with. Only the row's
/// host writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowE2e {
    pub v: u32,
    pub state: RowState,
    pub keys: Vec<RowKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
}

impl RowE2e {
    /// A new row key under `ak`: the field of a new encrypted row.
    pub fn mint(
        ak: &AccountKey,
        row_kind: &str,
        row_id: &str,
        state: RowState,
        since: Option<u64>,
    ) -> (Self, ContentKey) {
        let mut field = Self {
            v: FORMAT,
            state,
            keys: Vec::new(),
            since,
        };
        let key = field.rekey(ak, row_kind, row_id);
        (field, key)
    }

    /// Append a fresh key wrapped under `ak` (§3.6 re-key, or the 2³⁰-seal
    /// budget): writers switch to it as soon as they see it.
    pub fn rekey(&mut self, ak: &AccountKey, row_kind: &str, row_id: &str) -> ContentKey {
        let key = ContentKey::generate();
        self.keys.push(RowKey {
            id: key.id(),
            ak: ak.version(),
            wrap: wrap_key(ak, row_kind, row_id, &key),
        });
        key
    }

    /// `seen` (every key this device has kept for the row) followed by the
    /// row's keys it hasn't seen, in order: a stale row served by the Edge
    /// can't take a key away or roll writers back.
    pub fn union(seen: &[RowKey], row: &[RowKey]) -> Vec<RowKey> {
        let mut out = seen.to_vec();
        for key in row {
            if !out.iter().any(|known| known.id == key.id) {
                out.push(key.clone());
            }
        }
        out
    }

    /// Unwrap every key the ring can open. Keys under a version the ring
    /// lacks, or whose wrap fails, come back as refusals by key id.
    pub fn open_keys(
        keys: &[RowKey],
        ring: &KeyRing,
        row_kind: &str,
        row_id: &str,
    ) -> (Vec<ContentKey>, Vec<(KeyId, Refusal)>) {
        let mut opened = Vec::new();
        let mut refused = Vec::new();
        for key in keys {
            let Some(ak) = ring.get(key.ak) else {
                refused.push((key.id, Refusal::UnknownAccountKey));
                continue;
            };
            match unwrap_key(ak, row_kind, row_id, key.id, &key.wrap) {
                Ok(content) => opened.push(content),
                Err(refusal) => refused.push((key.id, refusal)),
            }
        }
        (opened, refused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_keys_are_bound_to_row_key_id_and_version() {
        let ak = AccountKey::from_bytes(2, [1; 32]);
        let key = ContentKey::from_parts([3; 8], [4; 32]);
        let wrap = wrap_key(&ak, "chats", "c1", &key);
        assert_eq!(unwrap_key(&ak, "chats", "c1", [3; 8], &wrap).unwrap(), key);
        for (kind, id, key_id) in [
            ("bots", "c1", [3; 8]),
            ("chats", "c2", [3; 8]),
            ("chats", "c1", [5; 8]),
        ] {
            assert_eq!(
                unwrap_key(&ak, kind, id, key_id, &wrap),
                Err(Refusal::FailedAuthentication)
            );
        }
        let v3 = AccountKey::from_bytes(3, [1; 32]);
        assert_eq!(
            unwrap_key(&v3, "chats", "c1", [3; 8], &wrap),
            Err(Refusal::FailedAuthentication),
            "same bytes, other version"
        );
    }

    #[test]
    fn the_ring_wrap_carries_the_previous_version() {
        let v1 = AccountKey::from_bytes(1, [1; 32]);
        let v2 = AccountKey::from_bytes(2, [2; 32]);
        let wrap = wrap_ring(&v2, &v1, [9; 12]);
        assert_eq!(unwrap_ring(&v2, &wrap).unwrap(), v1);
        let v3 = AccountKey::from_bytes(3, [2; 32]);
        assert_eq!(unwrap_ring(&v3, &wrap), Err(Refusal::FailedAuthentication));
    }

    #[test]
    fn rows_union_their_keys_and_write_with_the_last() {
        let v1 = AccountKey::from_bytes(1, [1; 32]);
        let v2 = AccountKey::from_bytes(2, [2; 32]);
        let (mut field, first) = RowE2e::mint(&v1, "chats", "c", RowState::On, Some(5));
        let seen = field.keys.clone();
        let second = field.rekey(&v2, "chats", "c");
        assert_eq!(field.keys.last().unwrap().id, second.id());
        // A stale row (only the first key) doesn't roll a reader back.
        let union = RowE2e::union(&field.keys, &seen);
        assert_eq!(union, field.keys);
        let union = RowE2e::union(&seen, &field.keys);
        assert_eq!(union.last().unwrap().id, second.id());
        let mut ring = KeyRing::default();
        ring.insert(v1);
        let (opened, refused) = RowE2e::open_keys(&union, &ring, "chats", "c");
        assert_eq!(opened, vec![first]);
        assert_eq!(refused, vec![(second.id(), Refusal::UnknownAccountKey)]);
        let json = serde_json::to_value(&field).unwrap();
        assert_eq!(json["state"], "on");
        assert_eq!(json["v"], 1);
        assert_eq!(json["keys"][0]["id"].as_str().unwrap().len(), 16);
        assert_eq!(json["keys"][0]["wrap"].as_str().unwrap().len(), 80);
        assert_eq!(serde_json::from_value::<RowE2e>(json).unwrap(), field);
    }
}
