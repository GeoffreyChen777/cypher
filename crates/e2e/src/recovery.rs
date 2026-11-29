//! The recovery passphrase (§3.7): normalised, stretched with Argon2id
//! (RFC 9106) into a seed, the seed into an X25519 key pair. The AK is sealed
//! to the public half like to any member, so a rotation needs no passphrase;
//! the private half exists only while the owner types it.
//!
//! ```text
//! normalize(p) = NFKC(p), trimmed, every run of whitespace one space
//! seed         = Argon2id(normalize(p), salt, m, t, p, 32)
//! recoveryPriv = HKDF-SHA256(ikm = seed, salt = "", info = "cypher-e2e-recovery-x25519-v1", 32)
//! ```

use argon2::{Algorithm, Argon2, AssociatedData, Block, ParamsBuilder, Version};
use cypher_trust::DeviceKeys;
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use unicode_normalization::UnicodeNormalization;
use zeroize::Zeroizing;

use crate::encoding::{hex_bytes, put_str, random};
use crate::keys::{ChainState, x25519_public};
use crate::{FORMAT, Refusal};

/// The fewest characters (Unicode scalar values, after normalising) a
/// passphrase may have.
pub const MIN_CHARS: usize = 12;
pub const ALGORITHM: &str = "argon2id";
/// RFC 9106's second recommended setting with one lane: 64 MiB, 3 passes.
pub const DEFAULT_M_KIB: u32 = 65_536;
pub const DEFAULT_T: u32 = 3;
pub const DEFAULT_P: u32 = 1;
/// Bounds a record's parameters must stay within: a record is data from the
/// Edge, and a phone must not be made to allocate gigabytes.
pub const M_KIB_RANGE: std::ops::RangeInclusive<u32> = 19_456..=262_144;
pub const T_RANGE: std::ops::RangeInclusive<u32> = 1..=10;
pub const P_RANGE: std::ops::RangeInclusive<u32> = 1..=4;

const HKDF_INFO: &[u8] = b"cypher-e2e-recovery-x25519-v1";
const REC_DOMAIN: &[u8] = b"cypher-e2e-rec-v1\0";
/// The pairing-code alphabet (Crockford base32).
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const SUGGESTED_SYMBOLS: usize = 20;

/// NFKC, trimmed, runs of (Unicode `White_Space`) whitespace to one space.
pub fn normalize(passphrase: &str) -> String {
    let nfkc: String = passphrase.nfkc().collect();
    nfkc.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The normalised passphrase, if it is long enough.
pub fn validate(passphrase: &str) -> Result<Zeroizing<String>, Refusal> {
    let normalized = Zeroizing::new(normalize(passphrase));
    if normalized.chars().count() < MIN_CHARS {
        return Err(Refusal::PassphraseTooShort);
    }
    Ok(normalized)
}

/// "Suggest one": 20 random Crockford base32 symbols (100 bits) in groups
/// of four, `XXXX-XXXX-XXXX-XXXX-XXXX`.
pub fn suggest() -> String {
    let bytes: [u8; SUGGESTED_SYMBOLS] = random();
    let symbols: Vec<char> = bytes
        .iter()
        .map(|b| ALPHABET[(b & 31) as usize] as char)
        .collect();
    symbols
        .chunks(4)
        .map(|chunk| chunk.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-")
}

/// Argon2id's parameters as the record carries them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParams {
    pub alg: String,
    /// Memory in KiB.
    pub m: u32,
    pub t: u32,
    pub p: u32,
    #[serde(with = "hex_bytes")]
    pub salt: [u8; 16],
}

impl KdfParams {
    /// The defaults with a fresh random salt.
    pub fn generate() -> Self {
        Self::with_salt(random())
    }

    pub fn with_salt(salt: [u8; 16]) -> Self {
        Self {
            alg: ALGORITHM.to_string(),
            m: DEFAULT_M_KIB,
            t: DEFAULT_T,
            p: DEFAULT_P,
            salt,
        }
    }

    pub fn check(&self) -> Result<(), Refusal> {
        if self.alg != ALGORITHM
            || !M_KIB_RANGE.contains(&self.m)
            || !T_RANGE.contains(&self.t)
            || !P_RANGE.contains(&self.p)
        {
            return Err(Refusal::BadKdfParams);
        }
        Ok(())
    }
}

/// Raw Argon2id (version 0x13) with RFC 9106's optional secret and
/// associated data — the RFC's vectors; the passphrase path uses neither.
#[allow(clippy::too_many_arguments)] // RFC 9106's inputs, in its order
pub fn argon2id(
    password: &[u8],
    salt: &[u8],
    secret: &[u8],
    associated_data: &[u8],
    m_kib: u32,
    t: u32,
    p: u32,
    out: &mut [u8],
) -> Result<(), Refusal> {
    let mut params = ParamsBuilder::new();
    params
        .m_cost(m_kib)
        .t_cost(t)
        .p_cost(p)
        .output_len(out.len());
    if !associated_data.is_empty() {
        params.data(AssociatedData::new(associated_data).map_err(|_| Refusal::BadKdfParams)?);
    }
    let params = params.build().map_err(|_| Refusal::BadKdfParams)?;
    let mut memory = vec![Block::default(); params.block_count()];
    let argon = if secret.is_empty() {
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
    } else {
        Argon2::new_with_secret(secret, Algorithm::Argon2id, Version::V0x13, params)
            .map_err(|_| Refusal::BadKdfParams)?
    };
    argon
        .hash_password_into_with_memory(password, salt, out, &mut memory)
        .map_err(|_| Refusal::BadKdfParams)
}

/// `Argon2id(normalize(passphrase), salt, m, t, p, 32)`.
pub fn derive_seed(passphrase: &str, params: &KdfParams) -> Result<Zeroizing<[u8; 32]>, Refusal> {
    params.check()?;
    let normalized = validate(passphrase)?;
    let mut seed = Zeroizing::new([0u8; 32]);
    argon2id(
        normalized.as_bytes(),
        &params.salt,
        &[],
        &[],
        params.m,
        params.t,
        params.p,
        seed.as_mut_slice(),
    )?;
    Ok(seed)
}

/// The recovery X25519 key pair.
#[derive(Clone)]
pub struct RecoveryKey {
    secret: Zeroizing<[u8; 32]>,
    public: [u8; 32],
}

impl RecoveryKey {
    /// `HKDF-SHA256(seed, salt = "", info)` → the X25519 secret.
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        let mut secret = Zeroizing::new([0u8; 32]);
        Hkdf::<Sha256>::new(Some(&[]), seed)
            .expand(HKDF_INFO, secret.as_mut_slice())
            .expect("32 bytes is a valid HKDF-SHA256 length");
        let public = x25519_public(&secret);
        Self { secret, public }
    }

    /// Argon2id then HKDF: about a second on a phone.
    pub fn derive(passphrase: &str, params: &KdfParams) -> Result<Self, Refusal> {
        let seed = derive_seed(passphrase, params)?;
        Ok(Self::from_seed(&seed))
    }

    pub fn public(&self) -> [u8; 32] {
        self.public
    }

    pub(crate) fn secret(&self) -> Zeroizing<[u8; 32]> {
        self.secret.clone()
    }

    /// The raw secret — the vectors only.
    #[doc(hidden)]
    pub fn secret_for_tests(&self) -> [u8; 32] {
        *self.secret
    }
}

impl std::fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryKey")
            .field("public", &crate::encoding::hex(&self.public))
            .finish_non_exhaustive()
    }
}

/// The user's recovery record (`e2e_recovery`), replaced by compare-and-swap
/// on `rev`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryRecord {
    pub v: u32,
    pub rev: u32,
    pub kdf: KdfParams,
    #[serde(rename = "pub", with = "hex_bytes")]
    pub public: [u8; 32],
    pub by: String,
    pub at: u64,
    #[serde(with = "hex_bytes")]
    pub sig: [u8; 64],
}

impl RecoveryRecord {
    /// `"cypher-e2e-rec-v1\0" ‖ u32be(rev) ‖ lp(alg) ‖ u32be(m) ‖ u32be(t) ‖
    /// u32be(p) ‖ salt ‖ pub ‖ lp(by) ‖ u64be(at)`.
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut out = REC_DOMAIN.to_vec();
        out.extend_from_slice(&self.rev.to_be_bytes());
        put_str(&mut out, &self.kdf.alg);
        out.extend_from_slice(&self.kdf.m.to_be_bytes());
        out.extend_from_slice(&self.kdf.t.to_be_bytes());
        out.extend_from_slice(&self.kdf.p.to_be_bytes());
        out.extend_from_slice(&self.kdf.salt);
        out.extend_from_slice(&self.public);
        put_str(&mut out, &self.by);
        out.extend_from_slice(&self.at.to_be_bytes());
        out
    }

    pub fn create(
        signer: &DeviceKeys,
        rev: u32,
        kdf: KdfParams,
        public: [u8; 32],
        at: u64,
    ) -> Result<Self, Refusal> {
        kdf.check()?;
        let mut record = Self {
            v: FORMAT,
            rev,
            kdf,
            public,
            by: signer.device_id.clone(),
            at,
            sig: [0; 64],
        };
        record.sig = signer
            .sign_e2e(&record.signing_bytes())
            .expect("recovery signing bytes carry the e2e prefix");
        Ok(record)
    }

    /// Set up or change the passphrase: a fresh salt and key pair, `rev`.
    pub fn set_up(
        signer: &DeviceKeys,
        passphrase: &str,
        rev: u32,
        at: u64,
    ) -> Result<(Self, RecoveryKey), Refusal> {
        let kdf = KdfParams::generate();
        let key = RecoveryKey::derive(passphrase, &kdf)?;
        Ok((Self::create(signer, rev, kdf, key.public(), at)?, key))
    }

    /// The same content signed again with `rev + 1`: what a full-control
    /// member writes once the record's signer is no longer one (no
    /// passphrase needed).
    pub fn resign(&self, signer: &DeviceKeys, at: u64) -> Result<Self, Refusal> {
        Self::create(signer, self.rev + 1, self.kdf.clone(), self.public, at)
    }

    /// Shape, parameters and the signature of a current full-control member.
    pub fn verify(&self, chain: &ChainState) -> Result<(), Refusal> {
        if self.v != FORMAT {
            return Err(Refusal::UnsupportedFormat);
        }
        self.kdf.check()?;
        chain.verify_current_signer(&self.by, &self.signing_bytes(), &self.sig)
    }

    /// Derive the key pair from `passphrase` and check it is this record's.
    pub fn unlock(&self, passphrase: &str) -> Result<RecoveryKey, Refusal> {
        let key = RecoveryKey::derive(passphrase, &self.kdf)?;
        if key.public != self.public {
            return Err(Refusal::WrongPassphrase);
        }
        Ok(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_folds_compatibility_forms_and_whitespace() {
        assert_eq!(
            normalize("  correct\t horse\n\nbattery  "),
            "correct horse battery"
        );
        // Full-width letters and the ideographic space fold under NFKC.
        assert_eq!(normalize("ｐａｓｓ\u{3000}ｗｏｒｄ"), "pass word");
        // A decomposed é composes; CJK stays as it is.
        assert_eq!(normalize("caf\u{65}\u{301} 密码"), "caf\u{e9} 密码");
        assert_eq!(normalize("\u{a0}a\u{2003}b\u{a0}"), "a b");
        assert_eq!(
            validate("short words").unwrap_err(),
            Refusal::PassphraseTooShort
        );
        assert_eq!(
            &*validate(" 这是一个很长的恢复密码短语 ").unwrap(),
            "这是一个很长的恢复密码短语"
        );
    }

    #[test]
    fn suggestions_are_twenty_crockford_symbols() {
        let phrase = suggest();
        assert_eq!(phrase.len(), 24);
        let symbols: String = phrase.split('-').collect();
        assert_eq!(symbols.len(), 20);
        assert!(symbols.bytes().all(|b| ALPHABET.contains(&b)));
        assert_ne!(suggest(), phrase);
        assert!(validate(&phrase).is_ok());
    }

    #[test]
    fn parameters_out_of_bounds_are_refused() {
        let mut params = KdfParams::with_salt([0; 16]);
        assert!(params.check().is_ok());
        params.m = 4 * 1024 * 1024;
        assert_eq!(params.check(), Err(Refusal::BadKdfParams));
        params.m = DEFAULT_M_KIB;
        params.alg = "scrypt".into();
        assert_eq!(params.check(), Err(Refusal::BadKdfParams));
    }
}
