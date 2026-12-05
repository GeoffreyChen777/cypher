//! Byte encodings: lowercase hex and unpadded base64url on the JSON wire, and
//! the length-prefixed fields (`lp(x) = u32be(len) ‖ x`) of signed bytes and
//! associated data, as in `crates/trust/src/encoding.rs`.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::Refusal;

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn unhex_vec(text: &str) -> Result<Vec<u8>, Refusal> {
    if !text.len().is_multiple_of(2) {
        return Err(Refusal::Malformed);
    }
    (0..text.len() / 2)
        .map(|i| {
            text.get(i * 2..i * 2 + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or(Refusal::Malformed)
        })
        .collect()
}

pub(crate) fn unhex<const N: usize>(text: &str) -> Result<[u8; N], Refusal> {
    let bytes = unhex_vec(text)?;
    if text.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err(Refusal::Malformed);
    }
    bytes.try_into().map_err(|_| Refusal::Malformed)
}

pub(crate) fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn unb64(text: &str) -> Result<Vec<u8>, Refusal> {
    URL_SAFE_NO_PAD.decode(text).map_err(|_| Refusal::Malformed)
}

/// `u32be(len) ‖ bytes`.
pub(crate) fn put_lp(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// `lp(utf8)`.
pub(crate) fn put_str(out: &mut Vec<u8>, value: &str) {
    put_lp(out, value.as_bytes());
}

pub(crate) fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("the OS CSPRNG must be available");
    bytes
}

/// Serde adapters for fixed-size byte arrays as lowercase hex.
pub(crate) mod hex_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer, const N: usize>(
        bytes: &[u8; N],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&super::hex(bytes))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>, const N: usize>(
        deserializer: D,
    ) -> Result<[u8; N], D::Error> {
        let text = String::deserialize(deserializer)?;
        super::unhex(&text)
            .map_err(|_| serde::de::Error::custom(format!("expected {N} hex-encoded bytes")))
    }
}

/// Serde adapters for fixed-size byte arrays as unpadded base64url.
pub(crate) mod b64_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer, const N: usize>(
        bytes: &[u8; N],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&super::b64(bytes))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>, const N: usize>(
        deserializer: D,
    ) -> Result<[u8; N], D::Error> {
        let text = String::deserialize(deserializer)?;
        super::unb64(&text)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| serde::de::Error::custom(format!("expected {N} base64url bytes")))
    }
}

/// [`b64_bytes`] for an optional field (absent when `None`).
pub(crate) mod opt_b64_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer, const N: usize>(
        bytes: &Option<[u8; N]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match bytes {
            Some(bytes) => serializer.serialize_str(&super::b64(bytes)),
            None => serializer.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>, const N: usize>(
        deserializer: D,
    ) -> Result<Option<[u8; N]>, D::Error> {
        let Some(text) = Option::<String>::deserialize(deserializer)? else {
            return Ok(None);
        };
        super::unb64(&text)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .map(Some)
            .ok_or_else(|| serde::de::Error::custom(format!("expected {N} base64url bytes")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_and_base64url_round_trip_and_reject_bad_input() {
        assert_eq!(hex(&[0x00, 0xab, 0xff]), "00abff");
        assert_eq!(unhex::<3>("00abff").unwrap(), [0x00, 0xab, 0xff]);
        assert!(unhex::<3>("00ABFF").is_err(), "uppercase");
        assert!(unhex::<3>("00abf").is_err());
        assert!(unhex::<2>("00abff").is_err());
        assert!(unhex::<1>("é0").is_err());
        assert_eq!(b64(&[0xfb, 0xff]), "-_8");
        assert_eq!(unb64("-_8").unwrap(), [0xfb, 0xff]);
        assert!(unb64("-_8=").is_err(), "padding");
        assert!(unb64("+/8").is_err(), "standard alphabet");
        let mut out = Vec::new();
        put_str(&mut out, "ab");
        assert_eq!(out, [0, 0, 0, 2, b'a', b'b']);
    }
}
