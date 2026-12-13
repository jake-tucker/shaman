//! Domain-separated 32-byte BLAKE3 identity fingerprints (ADR-0115).
//!
//! Computed via BLAKE3 `derive_key` with exact UTF-8 context
//! `"Shaman identity fingerprint v1"` over the canonical identity bytes
//! (`01 || strategy || DER SubjectPublicKeyInfo`).

use std::{
    fmt,
    hash::{Hash, Hasher},
    str::FromStr,
};

use subtle::ConstantTimeEq;

/// Exact UTF-8 context string for BLAKE3 derive-key mode.
pub const FINGERPRINT_CONTEXT: &str = "Shaman identity fingerprint v1";

/// Length of a raw binary fingerprint in bytes.
pub const FINGERPRINT_LEN: usize = 32;

/// Length of a canonical lowercase hex fingerprint string in ASCII bytes.
pub const FINGERPRINT_HEX_LEN: usize = 64;

/// Why parsing a [`Fingerprint`] failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FingerprintError {
    /// Binary input was not 32 bytes, or hex input was not 64 ASCII characters.
    InvalidLength { expected: usize, actual: usize },
    /// Hex input contained a non-lowercase-hex byte (uppercase `A`–`F` is rejected).
    InvalidHex,
}

impl fmt::Display for FingerprintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength { expected, actual } => {
                write!(
                    f,
                    "invalid fingerprint length: expected {expected} bytes, got {actual}"
                )
            }
            Self::InvalidHex => {
                f.write_str("invalid fingerprint hex: expected 64 lowercase hexadecimal characters")
            }
        }
    }
}

impl std::error::Error for FingerprintError {}

/// The full 32-byte BLAKE3-256 pin of a canonical identity.
///
/// Equality is constant-time (`subtle::ConstantTimeEq`). Text encodings use
/// 64 lowercase hexadecimal digits; binary protocols use all 32 raw bytes.
#[derive(Clone, Copy)]
pub struct Fingerprint([u8; FINGERPRINT_LEN]);

impl Fingerprint {
    /// Length of a full identity fingerprint in bytes.
    pub const LEN: usize = FINGERPRINT_LEN;

    /// Computes the fingerprint of canonical identity bytes (`01 || strategy || DER SPKI`).
    pub fn compute(canonical_identity_bytes: &[u8]) -> Self {
        Self(blake3::derive_key(
            FINGERPRINT_CONTEXT,
            canonical_identity_bytes,
        ))
    }

    /// Wraps 32 raw fingerprint bytes.
    pub const fn from_bytes(bytes: [u8; FINGERPRINT_LEN]) -> Self {
        Self(bytes)
    }

    /// Parses 32 raw fingerprint bytes from a slice.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, FingerprintError> {
        let array: [u8; FINGERPRINT_LEN] =
            bytes
                .try_into()
                .map_err(|_| FingerprintError::InvalidLength {
                    expected: FINGERPRINT_LEN,
                    actual: bytes.len(),
                })?;
        Ok(Self(array))
    }

    /// The raw 32 bytes of this fingerprint.
    pub const fn as_bytes(&self) -> &[u8; FINGERPRINT_LEN] {
        &self.0
    }

    /// Consumes this fingerprint and returns its 32 raw bytes.
    pub const fn into_bytes(self) -> [u8; FINGERPRINT_LEN] {
        self.0
    }

    /// Formats this fingerprint as 64 lowercase hexadecimal characters.
    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(FINGERPRINT_HEX_LEN);
        for &byte in &self.0 {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }

    /// The short 8-character lowercase hex prefix used for display recognition.
    pub fn short_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(8);
        for &byte in &self.0[..4] {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }

    /// Parses a canonical 64-character lowercase hexadecimal fingerprint.
    ///
    /// Uppercase hex, whitespace, prefixes, and short/long strings are rejected.
    pub fn from_hex(hex: &str) -> Result<Self, FingerprintError> {
        let raw = hex.as_bytes();
        if raw.len() != FINGERPRINT_HEX_LEN {
            return Err(FingerprintError::InvalidLength {
                expected: FINGERPRINT_HEX_LEN,
                actual: raw.len(),
            });
        }
        let mut bytes = [0u8; FINGERPRINT_LEN];
        let (pairs, _) = raw.as_chunks::<2>();
        for (i, &[hi_char, lo_char]) in pairs.iter().enumerate() {
            let hi = decode_lower_nibble(hi_char)?;
            let lo = decode_lower_nibble(lo_char)?;
            bytes[i] = (hi << 4) | lo;
        }
        Ok(Self(bytes))
    }
}

fn decode_lower_nibble(byte: u8) -> Result<u8, FingerprintError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(FingerprintError::InvalidHex),
    }
}

impl ConstantTimeEq for Fingerprint {
    fn ct_eq(&self, other: &Self) -> subtle::Choice {
        self.0.ct_eq(&other.0)
    }
}

impl PartialEq for Fingerprint {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.ct_eq(other))
    }
}

impl Eq for Fingerprint {}

impl Hash for Fingerprint {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl PartialOrd for Fingerprint {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Fingerprint {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}

impl From<[u8; FINGERPRINT_LEN]> for Fingerprint {
    fn from(bytes: [u8; FINGERPRINT_LEN]) -> Self {
        Self(bytes)
    }
}

impl TryFrom<&[u8]> for Fingerprint {
    type Error = FingerprintError;

    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        Self::from_slice(bytes)
    }
}

impl AsRef<[u8]> for Fingerprint {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fingerprint({})", self.to_hex())
    }
}

impl FromStr for Fingerprint {
    type Err = FingerprintError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_hex(s)
    }
}
