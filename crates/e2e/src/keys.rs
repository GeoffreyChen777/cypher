//! The account key (AK): its versions, the signed records that publish them
//! (§3.2), the ring each version carries, the HPKE envelopes that seal a
//! version to a recipient (§3.3), who gets one (§3.5) and rotation (§3.6).
//!
//! Every record is checked against the trust chain ([`ChainState`]): an AK
//! record's minter must be a full-control member at the chain position the
//! record names (`chainSeq`), an envelope's writer a full-control member at
//! or after it. The Edge stores the records but can't forge one, and a key
//! that doesn't match its record's commitment is refused.

use std::collections::BTreeMap;

use cypher_trust::{DeviceKeys, DevicePublic, EntryKind, TrustChain};
use hpke::rand_core::{CryptoRng, RngCore};
use hpke::{Deserializable, OpModeR, OpModeS, Serializable};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::encoding::{b64_bytes, hex, hex_bytes, opt_b64_bytes, put_lp, put_str, random, unhex};
use crate::recovery::{RecoveryKey, RecoveryRecord};
use crate::wrap::{WRAP_LEN, unwrap_ring, wrap_ring};
use crate::{FORMAT, Refusal};

type Kem = hpke::kem::X25519HkdfSha256;
type Kdf = hpke::kdf::HkdfSha256;
type HpkeAead = hpke::aead::ChaCha20Poly1305;

/// The recipient name of the envelope sealed to the recovery key.
pub const RECOVERY: &str = "recovery";

const COMMIT_DOMAIN: &[u8] = b"cypher-e2e-ak-commit-v1\0";
const KEY_DOMAIN: &[u8] = b"cypher-e2e-key-v1\0";
const ENV_DOMAIN: &[u8] = b"cypher-e2e-env-v1\0";
const INFO_DOMAIN: &[u8] = b"cypher-e2e-ak-v1\0";

// ── the account key ─────────────────────────────────────────────────────────

/// One version of the account key.
#[derive(Clone)]
pub struct AccountKey {
    version: u32,
    key: Zeroizing<[u8; 32]>,
}

impl AccountKey {
    pub fn generate(version: u32) -> Self {
        Self::from_bytes(version, random())
    }

    pub fn from_bytes(version: u32, key: [u8; 32]) -> Self {
        Self {
            version,
            key: Zeroizing::new(key),
        }
    }

    pub fn version(&self) -> u32 {
        self.version
    }

    pub(crate) fn bytes(&self) -> &[u8; 32] {
        &self.key
    }

    /// The raw key, for the device's key store.
    pub fn secret(&self) -> Zeroizing<[u8; 32]> {
        self.key.clone()
    }

    /// `SHA-256("cypher-e2e-ak-commit-v1\0" ‖ u32be(version) ‖ AK)`.
    pub fn commit(&self) -> [u8; 32] {
        commit(self.version, &self.key)
    }
}

fn commit(version: u32, key: &[u8; 32]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(COMMIT_DOMAIN);
    hasher.update(version.to_be_bytes());
    hasher.update(key);
    hasher.finalize().into()
}

impl std::fmt::Debug for AccountKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountKey")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

impl PartialEq for AccountKey {
    fn eq(&self, other: &Self) -> bool {
        self.version == other.version && *self.key == *other.key
    }
}

// ── the chain, by position ──────────────────────────────────────────────────

/// A verified trust chain replayed position by position: who was a
/// full-control member after each prefix, and where devices were removed.
#[derive(Debug, Clone)]
pub struct ChainState {
    chain: TrustChain,
    /// `positions[l]`: members after the first `l` entries, with whether
    /// each is receive-only.
    positions: Vec<BTreeMap<String, (DevicePublic, bool)>>,
    /// Indexes of the `remove` entries.
    removes: Vec<u64>,
}

/// What a device was at one chain position.
enum Standing<'a> {
    FullControl(&'a DevicePublic),
    ReceiveOnly,
    Outside,
}

impl ChainState {
    pub fn new(chain: &TrustChain) -> Self {
        let mut replay = TrustChain::default();
        let mut positions = vec![BTreeMap::new()];
        let mut removes = Vec::new();
        for entry in chain.entries() {
            if entry.kind == EntryKind::Remove {
                removes.push(entry.seq);
            }
            replay
                .append(entry.clone())
                .expect("a verified chain replays");
            positions.push(
                replay
                    .members()
                    .map(|member| {
                        (
                            member.id.clone(),
                            (member.clone(), replay.is_receive_only(&member.id)),
                        )
                    })
                    .collect(),
            );
        }
        Self {
            chain: chain.clone(),
            positions,
            removes,
        }
    }

    /// The chain itself, at its head.
    pub fn chain(&self) -> &TrustChain {
        &self.chain
    }

    /// Entries in the chain.
    pub fn len(&self) -> u64 {
        self.chain.entries().len() as u64
    }

    pub fn is_empty(&self) -> bool {
        self.chain.is_empty()
    }

    fn standing(&self, position: u64, device: &str) -> Standing<'_> {
        match self
            .positions
            .get(position as usize)
            .and_then(|members| members.get(device))
        {
            Some((public, false)) => Standing::FullControl(public),
            Some((_, true)) => Standing::ReceiveOnly,
            None => Standing::Outside,
        }
    }

    /// `device`'s record if it was a full-control member after the first
    /// `position` entries.
    pub fn full_control_at(&self, position: u64, device: &str) -> Option<&DevicePublic> {
        match self.standing(position, device) {
            Standing::FullControl(public) => Some(public),
            _ => None,
        }
    }

    /// `device`'s record if it is a full-control member now.
    pub fn full_control_now(&self, device: &str) -> Option<&DevicePublic> {
        self.full_control_at(self.len(), device)
    }

    /// Whether a member was removed at or after `position` (an AK minted at
    /// that chain length is then due for rotation, §3.6).
    pub fn removed_since(&self, position: u64) -> bool {
        self.removes.iter().any(|&seq| seq >= position)
    }

    /// Verify `signature` over `bytes` by `device` as it stood at some
    /// position in `from..=len`, full control required.
    fn verify_signer_from(
        &self,
        from: u64,
        device: &str,
        bytes: &[u8],
        signature: &[u8; 64],
    ) -> Result<(), Refusal> {
        if from > self.len() {
            return Err(Refusal::ChainBehind);
        }
        let mut refusal = Refusal::SignerNotMember;
        let mut tried: Vec<&DevicePublic> = Vec::new();
        for position in from..=self.len() {
            match self.standing(position, device) {
                Standing::FullControl(public) => {
                    if tried.contains(&public) {
                        continue;
                    }
                    if public.verify_e2e(bytes, signature) {
                        return Ok(());
                    }
                    tried.push(public);
                    refusal = Refusal::BadSignature;
                }
                Standing::ReceiveOnly if refusal == Refusal::SignerNotMember => {
                    refusal = Refusal::SignerReceiveOnly;
                }
                _ => {}
            }
        }
        Err(refusal)
    }

    /// Verify a signature by `device` as a full-control member at exactly
    /// `position`.
    fn verify_signer_at(
        &self,
        position: u64,
        device: &str,
        bytes: &[u8],
        signature: &[u8; 64],
    ) -> Result<(), Refusal> {
        if position > self.len() {
            return Err(Refusal::ChainBehind);
        }
        match self.standing(position, device) {
            Standing::FullControl(public) if public.verify_e2e(bytes, signature) => Ok(()),
            Standing::FullControl(_) => Err(Refusal::BadSignature),
            Standing::ReceiveOnly => Err(Refusal::SignerReceiveOnly),
            Standing::Outside => Err(Refusal::SignerNotMember),
        }
    }

    /// Verify a signature by `device` as a full-control member now: the
    /// rule for the recovery and policy records, which carry no chain
    /// position (a removed device's keys can't sign a new one).
    pub(crate) fn verify_current_signer(
        &self,
        device: &str,
        bytes: &[u8],
        signature: &[u8; 64],
    ) -> Result<(), Refusal> {
        self.verify_signer_at(self.len(), device, bytes, signature)
    }
}

fn sign(signer: &DeviceKeys, bytes: &[u8]) -> [u8; 64] {
    signer
        .sign_e2e(bytes)
        .expect("e2e signing bytes carry an e2e prefix")
}

// ── AK records (§3.2) ───────────────────────────────────────────────────────

/// One AK version as published in the TrustRoom (`e2e_keys`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AkRecord {
    pub v: u32,
    pub version: u32,
    #[serde(with = "hex_bytes")]
    pub commit: [u8; 32],
    /// The minter's verified chain length when it minted this version.
    pub chain_seq: u64,
    /// AK v(version−1) wrapped under this version; absent for version 1.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "opt_b64_bytes"
    )]
    pub prev: Option<[u8; WRAP_LEN]>,
    pub by: String,
    pub at: u64,
    #[serde(with = "hex_bytes")]
    pub sig: [u8; 64],
}

impl AkRecord {
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut out = KEY_DOMAIN.to_vec();
        out.extend_from_slice(&self.version.to_be_bytes());
        out.extend_from_slice(&self.commit);
        out.extend_from_slice(&self.chain_seq.to_be_bytes());
        put_lp(
            &mut out,
            self.prev.as_ref().map_or(&[][..], |prev| &prev[..]),
        );
        put_str(&mut out, &self.by);
        out.extend_from_slice(&self.at.to_be_bytes());
        out
    }

    /// The record publishing `key`, minted by `signer` at the head of
    /// `chain`; `prev` is the version before it.
    pub fn mint(
        signer: &DeviceKeys,
        chain: &ChainState,
        key: &AccountKey,
        prev: Option<&AccountKey>,
        at: u64,
    ) -> Result<Self, Refusal> {
        Self::mint_with_nonce(signer, chain, key, prev, at, random())
    }

    #[doc(hidden)]
    pub fn mint_with_nonce(
        signer: &DeviceKeys,
        chain: &ChainState,
        key: &AccountKey,
        prev: Option<&AccountKey>,
        at: u64,
        nonce: [u8; 12],
    ) -> Result<Self, Refusal> {
        let expected_prev = key.version().checked_sub(1).filter(|&v| v > 0);
        if key.version() == 0 || prev.map(AccountKey::version) != expected_prev {
            return Err(Refusal::Malformed);
        }
        chain
            .full_control_now(&signer.device_id)
            .ok_or(Refusal::SignerNotMember)?;
        let mut record = Self {
            v: FORMAT,
            version: key.version(),
            commit: key.commit(),
            chain_seq: chain.len(),
            prev: prev.map(|older| wrap_ring(key, older, nonce)),
            by: signer.device_id.clone(),
            at,
            sig: [0; 64],
        };
        record.sig = sign(signer, &record.signing_bytes());
        Ok(record)
    }

    /// The record's shape and signature against the chain.
    pub fn verify(&self, chain: &ChainState) -> Result<(), Refusal> {
        if self.v != FORMAT {
            return Err(Refusal::UnsupportedFormat);
        }
        if self.version == 0 || (self.version == 1) != self.prev.is_none() || self.chain_seq == 0 {
            return Err(Refusal::Malformed);
        }
        chain.verify_signer_at(self.chain_seq, &self.by, &self.signing_bytes(), &self.sig)
    }

    /// Whether `key` is the key this record publishes.
    pub fn matches(&self, key: &AccountKey) -> bool {
        key.version() == self.version && key.commit() == self.commit
    }
}

/// Every published AK record, verified: versions `1..=n`, no gaps.
#[derive(Debug, Clone, Default)]
pub struct AkRecords {
    records: BTreeMap<u32, AkRecord>,
}

impl AkRecords {
    pub fn verify(chain: &ChainState, records: Vec<AkRecord>) -> Result<Self, Refusal> {
        let mut out = BTreeMap::new();
        for record in records {
            record.verify(chain)?;
            if out.insert(record.version, record).is_some() {
                return Err(Refusal::Malformed);
            }
        }
        if out.keys().copied().ne(1..=out.len() as u32) {
            return Err(Refusal::RingGap);
        }
        Ok(Self { records: out })
    }

    pub fn get(&self, version: u32) -> Option<&AkRecord> {
        self.records.get(&version)
    }

    pub fn newest(&self) -> Option<&AkRecord> {
        self.records.values().next_back()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// The compare-and-swap value the next `POST /trust/e2e/keys` expects.
    pub fn head(&self) -> u32 {
        self.records.len() as u32
    }

    /// Whether the newest version must be replaced: a member was removed at
    /// or after the chain length it was minted at (§3.6).
    pub fn rotation_due(&self, chain: &ChainState) -> bool {
        self.newest()
            .is_some_and(|newest| chain.removed_since(newest.chain_seq))
    }
}

// ── envelopes (§3.3) ────────────────────────────────────────────────────────

/// One AK version sealed to one recipient (`e2e_envelopes`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyEnvelope {
    pub v: u32,
    pub version: u32,
    /// A device id, or [`RECOVERY`].
    pub to: String,
    /// The recipient X25519 public key it was sealed to.
    #[serde(with = "hex_bytes")]
    pub to_key: [u8; 32],
    /// The HPKE encapsulated key.
    #[serde(with = "hex_bytes")]
    pub enc: [u8; 32],
    /// HPKE ciphertext of the 32-byte AK.
    #[serde(with = "b64_bytes")]
    pub ct: [u8; 48],
    pub by: String,
    pub at: u64,
    #[serde(with = "hex_bytes")]
    pub sig: [u8; 64],
}

/// `"cypher-e2e-ak-v1\0" ‖ u32be(version) ‖ lp(to) ‖ toKey`.
pub fn hpke_info(version: u32, to: &str, to_key: &[u8; 32]) -> Vec<u8> {
    let mut out = INFO_DOMAIN.to_vec();
    out.extend_from_slice(&version.to_be_bytes());
    put_str(&mut out, to);
    out.extend_from_slice(to_key);
    out
}

struct OsRng;

impl RngCore for OsRng {
    fn next_u32(&mut self) -> u32 {
        u32::from_le_bytes(random())
    }
    fn next_u64(&mut self) -> u64 {
        u64::from_le_bytes(random())
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        getrandom::fill(dest).expect("the OS CSPRNG must be available");
    }
}
impl CryptoRng for OsRng {}

/// Yields fixed bytes: HPKE's ephemeral key is `DeriveKeyPair(ikmE)` of
/// what the RNG gives (RFC 9180 §7.1.3), so the vectors fix `ikmE`.
struct FixedRng(Vec<u8>);

impl RngCore for FixedRng {
    fn next_u32(&mut self) -> u32 {
        let mut bytes = [0; 4];
        self.fill_bytes(&mut bytes);
        u32::from_le_bytes(bytes)
    }
    fn next_u64(&mut self) -> u64 {
        let mut bytes = [0; 8];
        self.fill_bytes(&mut bytes);
        u64::from_le_bytes(bytes)
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        assert!(self.0.len() >= dest.len(), "fixed RNG exhausted");
        let rest = self.0.split_off(dest.len());
        dest.copy_from_slice(&self.0);
        self.0 = rest;
    }
}
impl CryptoRng for FixedRng {}

/// RFC 9180 base-mode single-shot seal, DHKEM(X25519, HKDF-SHA256),
/// HKDF-SHA256, ChaCha20-Poly1305: `(enc, ct)`. `ikm_e` fixes the ephemeral
/// key (the vectors); `None` draws it from the OS.
#[doc(hidden)]
pub fn hpke_seal(
    to_key: &[u8; 32],
    info: &[u8],
    aad: &[u8],
    plaintext: &[u8],
    ikm_e: Option<[u8; 32]>,
) -> Result<([u8; 32], Vec<u8>), Refusal> {
    let public =
        <Kem as hpke::Kem>::PublicKey::from_bytes(to_key).map_err(|_| Refusal::Malformed)?;
    let sealed = match ikm_e {
        Some(ikm) => hpke::single_shot_seal::<HpkeAead, Kdf, Kem, _>(
            &OpModeS::Base,
            &public,
            info,
            plaintext,
            aad,
            &mut FixedRng(ikm.to_vec()),
        ),
        None => hpke::single_shot_seal::<HpkeAead, Kdf, Kem, _>(
            &OpModeS::Base,
            &public,
            info,
            plaintext,
            aad,
            &mut OsRng,
        ),
    };
    let (enc, ct) = sealed.map_err(|_| Refusal::Malformed)?;
    let enc: [u8; 32] = enc.to_bytes().into();
    Ok((enc, ct))
}

/// The open half of [`hpke_seal`].
#[doc(hidden)]
pub fn hpke_open(
    secret: &[u8; 32],
    enc: &[u8; 32],
    info: &[u8],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, Refusal> {
    let private =
        <Kem as hpke::Kem>::PrivateKey::from_bytes(secret).map_err(|_| Refusal::Malformed)?;
    let enc = <Kem as hpke::Kem>::EncappedKey::from_bytes(enc)
        .map_err(|_| Refusal::EnvelopeOpenFailed)?;
    hpke::single_shot_open::<HpkeAead, Kdf, Kem>(
        &OpModeR::Base,
        &private,
        &enc,
        info,
        ciphertext,
        aad,
    )
    .map(Zeroizing::new)
    .map_err(|_| Refusal::EnvelopeOpenFailed)
}

/// The X25519 public key of `secret` (clamped, as X25519 always is).
pub fn x25519_public(secret: &[u8; 32]) -> [u8; 32] {
    x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(*secret)).to_bytes()
}

impl KeyEnvelope {
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut out = ENV_DOMAIN.to_vec();
        out.extend_from_slice(&self.version.to_be_bytes());
        put_str(&mut out, &self.to);
        out.extend_from_slice(&self.to_key);
        out.extend_from_slice(&self.enc);
        out.extend_from_slice(&self.ct);
        put_str(&mut out, &self.by);
        out.extend_from_slice(&self.at.to_be_bytes());
        out
    }

    /// Seal `ak` to `to` at `to_key`, written by `writer`.
    pub fn seal(
        writer: &DeviceKeys,
        ak: &AccountKey,
        to: &str,
        to_key: [u8; 32],
        at: u64,
    ) -> Result<Self, Refusal> {
        Self::seal_inner(writer, ak, to, to_key, at, None)
    }

    #[doc(hidden)]
    pub fn seal_with_ikm(
        writer: &DeviceKeys,
        ak: &AccountKey,
        to: &str,
        to_key: [u8; 32],
        at: u64,
        ikm_e: [u8; 32],
    ) -> Result<Self, Refusal> {
        Self::seal_inner(writer, ak, to, to_key, at, Some(ikm_e))
    }

    fn seal_inner(
        writer: &DeviceKeys,
        ak: &AccountKey,
        to: &str,
        to_key: [u8; 32],
        at: u64,
        ikm_e: Option<[u8; 32]>,
    ) -> Result<Self, Refusal> {
        let info = hpke_info(ak.version(), to, &to_key);
        let (enc, ct) = hpke_seal(&to_key, &info, &ak.commit(), ak.bytes(), ikm_e)?;
        let mut envelope = Self {
            v: FORMAT,
            version: ak.version(),
            to: to.to_string(),
            to_key,
            enc,
            ct: ct.try_into().map_err(|_| Refusal::Malformed)?,
            by: writer.device_id.clone(),
            at,
            sig: [0; 64],
        };
        envelope.sig = sign(writer, &envelope.signing_bytes());
        Ok(envelope)
    }

    /// The envelope's signature: its writer was a full-control member at or
    /// after the chain position `record` was minted at.
    pub fn verify(&self, chain: &ChainState, record: &AkRecord) -> Result<(), Refusal> {
        if self.v != FORMAT {
            return Err(Refusal::UnsupportedFormat);
        }
        if self.version != record.version {
            return Err(Refusal::Malformed);
        }
        chain.verify_signer_from(record.chain_seq, &self.by, &self.signing_bytes(), &self.sig)
    }

    /// Open with the recipient's X25519 secret and check the key against
    /// `record`'s commitment.
    pub fn open(&self, secret: &[u8; 32], record: &AkRecord) -> Result<AccountKey, Refusal> {
        if self.version != record.version {
            return Err(Refusal::Malformed);
        }
        if x25519_public(secret) != self.to_key {
            return Err(Refusal::WrongRecipient);
        }
        let info = hpke_info(self.version, &self.to, &self.to_key);
        let plaintext = hpke_open(secret, &self.enc, &info, &record.commit, &self.ct)?;
        let bytes: [u8; 32] = plaintext
            .as_slice()
            .try_into()
            .map_err(|_| Refusal::EnvelopeOpenFailed)?;
        let key = AccountKey::from_bytes(self.version, bytes);
        if !record.matches(&key) {
            return Err(Refusal::CommitMismatch);
        }
        Ok(key)
    }

    /// Whether this envelope is for `id` at `dh_pub`.
    pub fn is_for(&self, id: &str, dh_pub: &[u8; 32]) -> bool {
        self.to == id && &self.to_key == dh_pub
    }
}

/// The envelopes among `envelopes` that verify, newest version first.
pub fn verified_envelopes(
    chain: &ChainState,
    records: &AkRecords,
    envelopes: &[KeyEnvelope],
) -> Vec<KeyEnvelope> {
    let mut out: Vec<KeyEnvelope> = envelopes
        .iter()
        .filter(|envelope| {
            records
                .get(envelope.version)
                .is_some_and(|record| envelope.verify(chain, record).is_ok())
        })
        .cloned()
        .collect();
    out.sort_by_key(|envelope| std::cmp::Reverse(envelope.version));
    out
}

// ── the ring ────────────────────────────────────────────────────────────────

/// Every AK version a device holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeyRing {
    keys: BTreeMap<u32, AccountKey>,
}

#[derive(Serialize, Deserialize)]
struct StoredRing {
    v: u32,
    keys: Vec<StoredKey>,
}

#[derive(Serialize, Deserialize)]
struct StoredKey {
    version: u32,
    key: String,
}

impl KeyRing {
    /// `newest` and every version before it, walking the records' `prev`
    /// wraps; each key is checked against its record's commitment.
    pub fn walk(newest: AccountKey, records: &AkRecords) -> Result<Self, Refusal> {
        let mut ring = Self::default();
        let mut key = newest;
        loop {
            let record = records
                .get(key.version())
                .ok_or(Refusal::UnknownAccountKey)?;
            if !record.matches(&key) {
                return Err(Refusal::CommitMismatch);
            }
            let next = match &record.prev {
                Some(prev) => Some(unwrap_ring(&key, prev)?),
                None => None,
            };
            ring.insert(key);
            match next {
                Some(older) => key = older,
                None => return Ok(ring),
            }
        }
    }

    pub fn insert(&mut self, key: AccountKey) {
        self.keys.insert(key.version(), key);
    }

    /// Add every version of `other`.
    pub fn merge(&mut self, other: KeyRing) {
        self.keys.extend(other.keys);
    }

    pub fn get(&self, version: u32) -> Option<&AccountKey> {
        self.keys.get(&version)
    }

    pub fn newest(&self) -> Option<&AccountKey> {
        self.keys.values().next_back()
    }

    pub fn versions(&self) -> impl DoubleEndedIterator<Item = u32> + '_ {
        self.keys.keys().copied()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The device's stored form (`e2e-keys.json`, Keychain `e2eKeys`).
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        let stored = StoredRing {
            v: FORMAT,
            keys: self
                .keys
                .values()
                .map(|key| StoredKey {
                    version: key.version(),
                    key: hex(key.bytes()),
                })
                .collect(),
        };
        Zeroizing::new(serde_json::to_vec(&stored).expect("the ring serializes"))
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Refusal> {
        let stored: StoredRing = serde_json::from_slice(bytes).map_err(|_| Refusal::Malformed)?;
        if stored.v != FORMAT {
            return Err(Refusal::UnsupportedFormat);
        }
        let mut ring = Self::default();
        for key in stored.keys {
            let bytes = Zeroizing::new(unhex::<32>(&key.key)?);
            ring.insert(AccountKey::from_bytes(key.version, *bytes));
        }
        Ok(ring)
    }

    /// Open the newest envelope sealed to this device (`keys`, its chain
    /// record) and walk the ring from it.
    pub fn unlock_device(
        keys: &DeviceKeys,
        chain: &ChainState,
        records: &AkRecords,
        envelopes: &[KeyEnvelope],
    ) -> Result<Self, Refusal> {
        let secret = keys.dh_secret();
        Self::unlock(&keys.device_id, &secret, chain, records, envelopes)
    }

    /// The same with the recovery key derived from the passphrase.
    pub fn unlock_recovery(
        recovery: &RecoveryKey,
        chain: &ChainState,
        records: &AkRecords,
        envelopes: &[KeyEnvelope],
    ) -> Result<Self, Refusal> {
        Self::unlock(RECOVERY, &recovery.secret(), chain, records, envelopes)
    }

    fn unlock(
        to: &str,
        secret: &[u8; 32],
        chain: &ChainState,
        records: &AkRecords,
        envelopes: &[KeyEnvelope],
    ) -> Result<Self, Refusal> {
        let public = x25519_public(secret);
        let mut last = Refusal::NoEnvelope;
        for envelope in verified_envelopes(chain, records, envelopes)
            .iter()
            .filter(|envelope| envelope.is_for(to, &public))
        {
            let record = records
                .get(envelope.version)
                .expect("verified envelopes have records");
            match envelope
                .open(secret, record)
                .and_then(|key| Self::walk(key, records))
            {
                Ok(ring) => return Ok(ring),
                Err(refusal) => last = refusal,
            }
        }
        Err(last)
    }
}

// ── who gets the key (§3.5) and rotation (§3.6) ─────────────────────────────

/// A recipient an envelope is due for: a member's id and chain key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipient {
    pub id: String,
    pub dh_pub: [u8; 32],
}

/// Full-control members without an envelope for `version` among the
/// (verified) `envelopes`. Receive-only members get one only when the owner
/// allows it ([`KeyEnvelope::seal`] to them is the allowance).
pub fn envelopes_due(
    chain: &ChainState,
    version: u32,
    envelopes: &[KeyEnvelope],
) -> Vec<Recipient> {
    chain
        .chain()
        .members()
        .filter(|member| !chain.chain().is_receive_only(&member.id))
        .filter(|member| {
            !envelopes.iter().any(|envelope| {
                envelope.version == version && envelope.is_for(&member.id, &member.dh_pub)
            })
        })
        .map(|member| Recipient {
            id: member.id.clone(),
            dh_pub: member.dh_pub,
        })
        .collect()
}

/// The envelopes `writer` (a key holder) owes the group for the ring's
/// newest version: what the approver writes right after a pairing's `add`
/// entry, and any key holder writes when it sees a member without one.
pub fn handover(
    writer: &DeviceKeys,
    chain: &ChainState,
    ring: &KeyRing,
    envelopes: &[KeyEnvelope],
    at: u64,
) -> Result<Vec<KeyEnvelope>, Refusal> {
    let ak = ring.newest().ok_or(Refusal::UnknownAccountKey)?;
    chain
        .full_control_now(&writer.device_id)
        .ok_or(Refusal::SignerNotMember)?;
    envelopes_due(chain, ak.version(), envelopes)
        .into_iter()
        .map(|recipient| KeyEnvelope::seal(writer, ak, &recipient.id, recipient.dh_pub, at))
        .collect()
}

/// A new AK version, its record and its envelopes, ready for
/// `POST /trust/e2e/keys` with `expect` = the previous version.
#[derive(Debug, Clone)]
pub struct Rotation {
    pub key: AccountKey,
    pub record: AkRecord,
    pub envelopes: Vec<KeyEnvelope>,
}

/// Mint AK v(n+1): sealed to the previous version's recipients that are
/// still members with the same chain key (allowed receive-only members
/// included), to every full-control member, and to the recovery key.
/// `envelopes` and `recovery` must be verified.
pub fn rotate(
    writer: &DeviceKeys,
    chain: &ChainState,
    ring: &KeyRing,
    records: &AkRecords,
    envelopes: &[KeyEnvelope],
    recovery: Option<&RecoveryRecord>,
    at: u64,
) -> Result<Rotation, Refusal> {
    let newest = records.newest().ok_or(Refusal::UnknownAccountKey)?;
    let current = ring.get(newest.version).ok_or(Refusal::UnknownAccountKey)?;
    let key = AccountKey::generate(newest.version + 1);
    let record = AkRecord::mint(writer, chain, &key, Some(current), at)?;
    let mut recipients: Vec<Recipient> = Vec::new();
    let mut add = |recipient: Recipient| {
        if !recipients.contains(&recipient) {
            recipients.push(recipient);
        }
    };
    for envelope in envelopes.iter().filter(|e| e.version == newest.version) {
        if let Some(member) = chain.chain().member(&envelope.to)
            && member.dh_pub == envelope.to_key
        {
            add(Recipient {
                id: member.id.clone(),
                dh_pub: member.dh_pub,
            });
        }
    }
    for recipient in envelopes_due(chain, key.version(), &[]) {
        add(recipient);
    }
    let mut sealed: Vec<KeyEnvelope> = recipients
        .iter()
        .map(|recipient| KeyEnvelope::seal(writer, &key, &recipient.id, recipient.dh_pub, at))
        .collect::<Result<_, _>>()?;
    if let Some(recovery) = recovery {
        sealed.push(KeyEnvelope::seal(
            writer,
            &key,
            RECOVERY,
            recovery.public,
            at,
        )?);
    }
    Ok(Rotation {
        key,
        record,
        envelopes: sealed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Group {
        a: DeviceKeys,
        b: DeviceKeys,
        c: DeviceKeys,
        chain: TrustChain,
    }

    /// A founds the group, adds B and C, turns on "Only paired devices" and
    /// makes C receive-only.
    fn group() -> Group {
        let a = DeviceKeys::generate("a");
        let b = DeviceKeys::generate("b");
        let c = DeviceKeys::generate("c");
        let mut chain = TrustChain::genesis(&a, "A", 1).unwrap();
        chain
            .append(chain.propose_add(&a, b.public("B"), 2).unwrap())
            .unwrap();
        chain
            .append(chain.propose_add(&a, c.public("C"), 3).unwrap())
            .unwrap();
        chain
            .append(chain.propose_policy(&a, true, 4).unwrap())
            .unwrap();
        chain
            .append(chain.propose_role(&a, "c", true, 5).unwrap())
            .unwrap();
        Group { a, b, c, chain }
    }

    #[test]
    fn records_verify_against_the_chain_position_they_name() {
        let g = group();
        let state = ChainState::new(&g.chain);
        let v1 = AccountKey::generate(1);
        let record = AkRecord::mint(&g.a, &state, &v1, None, 10).unwrap();
        assert_eq!(record.chain_seq, 5);
        record.verify(&state).unwrap();
        // The receive-only member can't mint; an outsider can't either.
        assert_eq!(
            AkRecord::mint(&g.c, &state, &v1, None, 10),
            Err(Refusal::SignerNotMember)
        );
        let mut forged = record.clone();
        forged.by = "c".into();
        forged.sig = g.c.sign_e2e(&forged.signing_bytes()).unwrap();
        assert_eq!(forged.verify(&state), Err(Refusal::SignerReceiveOnly));
        let mut early = record.clone();
        early.chain_seq = 1;
        early.by = "b".into();
        early.sig = g.b.sign_e2e(&early.signing_bytes()).unwrap();
        assert_eq!(
            early.verify(&state),
            Err(Refusal::SignerNotMember),
            "B joined at 2"
        );
        early.chain_seq = 2;
        early.sig = g.b.sign_e2e(&early.signing_bytes()).unwrap();
        early.verify(&state).unwrap();
        let mut ahead = record.clone();
        ahead.chain_seq = 9;
        assert_eq!(ahead.verify(&state), Err(Refusal::ChainBehind));
        let mut tampered = record.clone();
        tampered.at += 1;
        assert_eq!(tampered.verify(&state), Err(Refusal::BadSignature));
        let v2 = AccountKey::generate(2);
        assert_eq!(
            AkRecord::mint(&g.a, &state, &v2, None, 10),
            Err(Refusal::Malformed),
            "v2 needs v1"
        );
    }

    #[test]
    fn envelopes_open_only_for_their_recipient_and_commitment() {
        let g = group();
        let state = ChainState::new(&g.chain);
        let v1 = AccountKey::generate(1);
        let record = AkRecord::mint(&g.a, &state, &v1, None, 10).unwrap();
        let to_b = KeyEnvelope::seal(&g.a, &v1, "b", g.b.dh_public(), 11).unwrap();
        to_b.verify(&state, &record).unwrap();
        assert_eq!(to_b.open(&g.b.dh_secret(), &record).unwrap(), v1);
        assert_eq!(
            to_b.open(&g.a.dh_secret(), &record),
            Err(Refusal::WrongRecipient)
        );
        // A key sealed under a record's version but not its commitment.
        let other = AccountKey::generate(1);
        let wrong = KeyEnvelope::seal(&g.a, &other, "b", g.b.dh_public(), 11).unwrap();
        assert_eq!(
            wrong.open(&g.b.dh_secret(), &record),
            Err(Refusal::EnvelopeOpenFailed),
            "the commit is the HPKE aad"
        );
        // The recipient name is bound into `info`.
        let mut renamed = to_b.clone();
        renamed.to = "a".into();
        assert_eq!(
            renamed.open(&g.b.dh_secret(), &record),
            Err(Refusal::EnvelopeOpenFailed)
        );
        // Written by the receive-only member: refused.
        let by_c = KeyEnvelope::seal(&g.c, &v1, "b", g.b.dh_public(), 11).unwrap();
        assert_eq!(
            by_c.verify(&state, &record),
            Err(Refusal::SignerReceiveOnly)
        );
    }

    #[test]
    fn handover_then_rotation_after_a_removal() {
        let g = group();
        let mut chain = g.chain.clone();
        let state = ChainState::new(&chain);
        let v1 = AccountKey::generate(1);
        let record = AkRecord::mint(&g.a, &state, &v1, None, 10).unwrap();
        let records = AkRecords::verify(&state, vec![record.clone()]).unwrap();
        let mut ring = KeyRing::default();
        ring.insert(v1.clone());
        // A owes envelopes to A and B (full control), not to C.
        let due: Vec<_> = envelopes_due(&state, 1, &[])
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(due, ["a", "b"]);
        let mut envelopes = handover(&g.a, &state, &ring, &[], 11).unwrap();
        assert!(
            handover(&g.a, &state, &ring, &envelopes, 11)
                .unwrap()
                .is_empty()
        );
        // The owner allows C.
        envelopes.push(KeyEnvelope::seal(&g.a, &v1, "c", g.c.dh_public(), 12).unwrap());
        let c_ring = KeyRing::unlock_device(&g.c, &state, &records, &envelopes).unwrap();
        assert_eq!(c_ring, ring);
        // A new member D: due right after its `add`.
        let d = DeviceKeys::generate("d");
        chain
            .append(chain.propose_add(&g.b, d.public("D"), 13).unwrap())
            .unwrap();
        let state = ChainState::new(&chain);
        let due = handover(
            &g.b,
            &state,
            &KeyRing::unlock_device(&g.b, &state, &records, &envelopes).unwrap(),
            &envelopes,
            14,
        )
        .unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].to, "d");
        envelopes.extend(due);
        assert!(!records.rotation_due(&state));
        // B is removed: rotation is due; v2 goes to A, C (allowed), D.
        chain
            .append(chain.propose_remove(&g.a, "b", 15).unwrap())
            .unwrap();
        let state = ChainState::new(&chain);
        assert!(records.rotation_due(&state));
        let recovery = RecoveryKey::from_seed(&[5; 32]);
        let recovery_record = RecoveryRecord::create(
            &g.a,
            1,
            crate::KdfParams::with_salt([1; 16]),
            recovery.public(),
            15,
        )
        .unwrap();
        let verified = verified_envelopes(&state, &records, &envelopes);
        let rotation = rotate(
            &g.a,
            &state,
            &ring,
            &records,
            &verified,
            Some(&recovery_record),
            16,
        )
        .unwrap();
        let mut to: Vec<_> = rotation.envelopes.iter().map(|e| e.to.as_str()).collect();
        to.sort();
        assert_eq!(to, ["a", "c", "d", RECOVERY]);
        let mut all = vec![record, rotation.record.clone()];
        let records2 = AkRecords::verify(&state, all.clone()).unwrap();
        assert!(!records2.rotation_due(&state));
        let mut envelopes2 = envelopes.clone();
        envelopes2.extend(rotation.envelopes.clone());
        let d_ring = KeyRing::unlock_device(&d, &state, &records2, &envelopes2).unwrap();
        assert_eq!(d_ring.newest(), Some(&rotation.key));
        assert_eq!(d_ring.get(1), Some(&v1), "the ring walk");
        // B's old envelope still verifies (B was a member then) but only
        // gives v1; nothing new is sealed to B.
        let b_ring = KeyRing::unlock_device(&g.b, &state, &records2, &envelopes2).unwrap();
        assert_eq!(b_ring.newest().map(AccountKey::version), Some(1));
        let r_ring = KeyRing::unlock_recovery(&recovery, &state, &records2, &envelopes2).unwrap();
        assert_eq!(r_ring.newest(), Some(&rotation.key));
        // A gap in the published versions is refused.
        all.remove(0);
        assert_eq!(
            AkRecords::verify(&state, all).unwrap_err(),
            Refusal::RingGap
        );
    }

    #[test]
    fn the_ring_round_trips_through_storage() {
        let mut ring = KeyRing::default();
        ring.insert(AccountKey::from_bytes(1, [1; 32]));
        ring.insert(AccountKey::from_bytes(2, [2; 32]));
        assert_eq!(KeyRing::from_bytes(&ring.to_bytes()).unwrap(), ring);
        assert!(!format!("{ring:?}").contains("0101"));
    }
}
