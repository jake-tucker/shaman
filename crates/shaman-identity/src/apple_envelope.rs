//! Shaman envelope guarding opaque Apple Secure Enclave `dataRepresentation`
//! blobs before any CryptoKit initializer is selected (ADR-0116, Spec #1130, #1134).
//!
//! Opening a Secure Enclave blob with the wrong CryptoKit algorithm initializer
//! can abort the process. Both macOS and iOS therefore wrap every raw blob in
//! this fixed-header envelope:
//!
//! ```text
//! magic (4B: "SHMN") || format (1B: 0x01) || algorithm (1B) || reserved (2B: 0x00 0x00)
//!   || blob_len (4B big-endian u32, > 0) || raw_blob (blob_len bytes)
//!   || checksum (32B: BLAKE3(header || raw_blob))
//! ```
//!
//! Callers validate magic, format, reserved bytes, exact length, internal
//! BLAKE3 checksum, marker-recorded checksum, and expected algorithm **before**
//! selecting a CryptoKit initializer, and never guess by blob size. The
//! checksum detects accidents and mix-ups; it does not authenticate deliberate
//! edits.

use std::fmt;

use subtle::ConstantTimeEq;

use crate::Fingerprint;

/// Magic header prefix for Shaman's Apple Secure Enclave key envelope.
pub const APPLE_ENVELOPE_MAGIC: &[u8; 4] = b"SHMN";

/// Current Apple key envelope format version byte.
pub const APPLE_ENVELOPE_FORMAT_V1: u8 = 0x01;

/// Header length: magic (4) + format (1) + algorithm (1) + reserved (2) + blob_len (4).
pub const APPLE_ENVELOPE_HEADER_LEN: usize = 12;

/// BLAKE3 checksum length appended after the raw blob.
pub const APPLE_ENVELOPE_CHECKSUM_LEN: usize = 32;

/// Algorithm tag carried inside a Shaman [`AppleKeyEnvelope`].
///
/// Checked against the identity record BEFORE selecting a CryptoKit initializer
/// so a wrong-algorithm Secure Enclave blob can never abort the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AppleEnvelopeAlgorithm {
    MlDsa87 = 0x01,
    MlDsa65 = 0x02,
    P256 = 0x03,
}

impl AppleEnvelopeAlgorithm {
    /// Decodes a single-byte algorithm tag.
    pub const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0x01 => Some(Self::MlDsa87),
            0x02 => Some(Self::MlDsa65),
            0x03 => Some(Self::P256),
            _ => None,
        }
    }
}

/// Why decoding or validating an [`AppleKeyEnvelope`] failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppleEnvelopeError {
    EmptyBlob,
    Truncated,
    TrailingBytes,
    InvalidMagic,
    UnsupportedFormat(u8),
    InvalidReservedBytes,
    UnknownAlgorithmTag(u8),
    ChecksumMismatch,
    MarkerChecksumMismatch,
    AlgorithmMismatch {
        expected: AppleEnvelopeAlgorithm,
        actual: AppleEnvelopeAlgorithm,
    },
}

impl fmt::Display for AppleEnvelopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyBlob => f.write_str("Apple key envelope blob must not be empty"),
            Self::Truncated => f.write_str("Apple key envelope is truncated"),
            Self::TrailingBytes => f.write_str("Apple key envelope has trailing bytes"),
            Self::InvalidMagic => f.write_str("Apple key envelope magic header is invalid"),
            Self::UnsupportedFormat(v) => {
                write!(f, "unsupported Apple key envelope format version 0x{v:02x}")
            }
            Self::InvalidReservedBytes => {
                f.write_str("Apple key envelope reserved header bytes must be zero")
            }
            Self::UnknownAlgorithmTag(tag) => {
                write!(f, "unknown Apple key envelope algorithm tag 0x{tag:02x}")
            }
            Self::ChecksumMismatch => {
                f.write_str("Apple key envelope checksum does not match header and blob")
            }
            Self::MarkerChecksumMismatch => {
                f.write_str("Apple key envelope checksum does not match identity record")
            }
            Self::AlgorithmMismatch { expected, actual } => write!(
                f,
                "Apple key envelope algorithm mismatch: expected {expected:?}, got {actual:?}"
            ),
        }
    }
}

impl std::error::Error for AppleEnvelopeError {}

/// Shaman envelope wrapping an opaque Apple Secure Enclave `dataRepresentation`
/// blob with explicit format, algorithm tag, and BLAKE3 accident-detection
/// checksum over header and blob (Spec #1130, #1118).
pub struct AppleKeyEnvelope;

impl AppleKeyEnvelope {
    /// Encodes `blob` with `algorithm` into a Shaman envelope and returns
    /// `(envelope_bytes, checksum_hex)`.
    pub fn encode(
        algorithm: AppleEnvelopeAlgorithm,
        blob: &[u8],
    ) -> Result<(Vec<u8>, String), AppleEnvelopeError> {
        if blob.is_empty() {
            return Err(AppleEnvelopeError::EmptyBlob);
        }
        let blob_len = u32::try_from(blob.len()).map_err(|_| AppleEnvelopeError::TrailingBytes)?;
        let mut out = Vec::with_capacity(
            APPLE_ENVELOPE_HEADER_LEN + blob.len() + APPLE_ENVELOPE_CHECKSUM_LEN,
        );
        out.extend_from_slice(APPLE_ENVELOPE_MAGIC);
        out.push(APPLE_ENVELOPE_FORMAT_V1);
        out.push(algorithm as u8);
        out.extend_from_slice(&[0x00, 0x00]);
        out.extend_from_slice(&blob_len.to_be_bytes());
        out.extend_from_slice(blob);

        let checksum = blake3::hash(&out);
        let checksum_bytes = *checksum.as_bytes();
        out.extend_from_slice(&checksum_bytes);
        let checksum_hex = Fingerprint::from_bytes(checksum_bytes).to_hex();
        Ok((out, checksum_hex))
    }

    /// Validates magic, format, reserved bytes, exact length, BLAKE3 checksum
    /// of header+blob, record-recorded checksum, and expected algorithm BEFORE
    /// returning the raw CryptoKit blob. Never guesses by length.
    pub fn decode_and_verify(
        bytes: &[u8],
        expected_algorithm: AppleEnvelopeAlgorithm,
        expected_checksum_hex: &str,
    ) -> Result<Vec<u8>, AppleEnvelopeError> {
        if bytes.len() < APPLE_ENVELOPE_HEADER_LEN + APPLE_ENVELOPE_CHECKSUM_LEN {
            return Err(AppleEnvelopeError::Truncated);
        }
        if &bytes[..4] != APPLE_ENVELOPE_MAGIC {
            return Err(AppleEnvelopeError::InvalidMagic);
        }
        let format = bytes[4];
        if format != APPLE_ENVELOPE_FORMAT_V1 {
            return Err(AppleEnvelopeError::UnsupportedFormat(format));
        }
        let alg_byte = bytes[5];
        let actual_algorithm = AppleEnvelopeAlgorithm::from_byte(alg_byte)
            .ok_or(AppleEnvelopeError::UnknownAlgorithmTag(alg_byte))?;
        if bytes[6] != 0 || bytes[7] != 0 {
            return Err(AppleEnvelopeError::InvalidReservedBytes);
        }
        let blob_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        if blob_len == 0 {
            return Err(AppleEnvelopeError::EmptyBlob);
        }
        let expected_total = APPLE_ENVELOPE_HEADER_LEN
            .checked_add(blob_len)
            .and_then(|n| n.checked_add(APPLE_ENVELOPE_CHECKSUM_LEN))
            .ok_or(AppleEnvelopeError::Truncated)?;
        if bytes.len() < expected_total {
            return Err(AppleEnvelopeError::Truncated);
        }
        if bytes.len() > expected_total {
            return Err(AppleEnvelopeError::TrailingBytes);
        }

        let (payload, checksum_slice) = bytes.split_at(APPLE_ENVELOPE_HEADER_LEN + blob_len);
        let computed = blake3::hash(payload);
        if !bool::from(computed.as_bytes().ct_eq(checksum_slice)) {
            return Err(AppleEnvelopeError::ChecksumMismatch);
        }

        let expected_checksum = Fingerprint::from_hex(expected_checksum_hex)
            .map_err(|_| AppleEnvelopeError::MarkerChecksumMismatch)?;
        if !bool::from(computed.as_bytes().ct_eq(expected_checksum.as_bytes())) {
            return Err(AppleEnvelopeError::MarkerChecksumMismatch);
        }

        if actual_algorithm != expected_algorithm {
            return Err(AppleEnvelopeError::AlgorithmMismatch {
                expected: expected_algorithm,
                actual: actual_algorithm,
            });
        }

        Ok(payload[APPLE_ENVELOPE_HEADER_LEN..].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_all_algorithms_and_rejects_every_malformation() {
        for alg in [
            AppleEnvelopeAlgorithm::MlDsa87,
            AppleEnvelopeAlgorithm::MlDsa65,
            AppleEnvelopeAlgorithm::P256,
        ] {
            let raw = b"opaque-cryptokit-blob";
            let (encoded, checksum) = AppleKeyEnvelope::encode(alg, raw).unwrap();
            let decoded = AppleKeyEnvelope::decode_and_verify(&encoded, alg, &checksum).unwrap();
            assert_eq!(decoded, raw);
        }

        assert_eq!(
            AppleKeyEnvelope::encode(AppleEnvelopeAlgorithm::MlDsa87, b""),
            Err(AppleEnvelopeError::EmptyBlob)
        );

        let (encoded, checksum) =
            AppleKeyEnvelope::encode(AppleEnvelopeAlgorithm::MlDsa87, b"raw-blob").unwrap();

        let mut bad_magic = encoded.clone();
        bad_magic[0] ^= 0xff;
        assert_eq!(
            AppleKeyEnvelope::decode_and_verify(
                &bad_magic,
                AppleEnvelopeAlgorithm::MlDsa87,
                &checksum,
            ),
            Err(AppleEnvelopeError::InvalidMagic)
        );

        let mut bad_format = encoded.clone();
        bad_format[4] = 0x02;
        assert_eq!(
            AppleKeyEnvelope::decode_and_verify(
                &bad_format,
                AppleEnvelopeAlgorithm::MlDsa87,
                &checksum,
            ),
            Err(AppleEnvelopeError::UnsupportedFormat(0x02))
        );

        let mut bad_alg = encoded.clone();
        bad_alg[5] = 0x99;
        assert_eq!(
            AppleKeyEnvelope::decode_and_verify(
                &bad_alg,
                AppleEnvelopeAlgorithm::MlDsa87,
                &checksum,
            ),
            Err(AppleEnvelopeError::UnknownAlgorithmTag(0x99))
        );

        let mut bad_reserved = encoded.clone();
        bad_reserved[6] = 0x01;
        assert_eq!(
            AppleKeyEnvelope::decode_and_verify(
                &bad_reserved,
                AppleEnvelopeAlgorithm::MlDsa87,
                &checksum,
            ),
            Err(AppleEnvelopeError::InvalidReservedBytes)
        );
    }
}
