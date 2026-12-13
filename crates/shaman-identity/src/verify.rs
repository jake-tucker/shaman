//! Signature verification for all four canonical identity rows (ADR-0115).
//!
//! - Standalone ML-DSA-65 and ML-DSA-87: RFC 9881 / FIPS 204 pure ML-DSA with
//!   empty context (`b""`).
//! - Hybrid `id-MLDSA65-ECDSA-P256-SHA512`: RFC 10073 composite with empty
//!   external context, exact prefix `"CompositeAlgorithmSignatures2025"`, exact
//!   label `"COMPSIG-MLDSA65-ECDSA-P256-SHA512"`, SHA-512 prehash, ML-DSA-65
//!   with inner context equal to the label, and strict DER ECDSA-P256-SHA256.

use std::fmt;

use libcrux_ml_dsa::{
    ml_dsa_65::{self, MLDSA65Signature, MLDSA65VerificationKey},
    ml_dsa_87::{self, MLDSA87Signature, MLDSA87VerificationKey},
};
use ring::{
    digest::{self, SHA512},
    signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey},
};

use crate::{
    codec::{
        COMPOSITE_SIGNATURE_MAX_LEN, COMPOSITE_SIGNATURE_MIN_LEN, CanonicalIdentity, DecodeError,
        ML_DSA_65_SIGNATURE_LEN, ML_DSA_87_SIGNATURE_LEN, PublicKeyMaterial, TlsSignatureScheme,
    },
    fingerprint::Fingerprint,
    p256::validate_strict_der_ecdsa_p256_signature,
};

/// RFC 10073 composite message representative prefix (`32` bytes).
pub const COMPOSITE_PREFIX: &[u8; 32] = b"CompositeAlgorithmSignatures2025";

/// RFC 10073 domain label for `id-MLDSA65-ECDSA-P256-SHA512` (`33` bytes).
pub const COMPOSITE_LABEL: &[u8; 33] = b"COMPSIG-MLDSA65-ECDSA-P256-SHA512";

/// Byte length of the RFC 10073 message representative `M'` with empty external
/// context: `32 (Prefix) + 33 (Label) + 1 (len(ctx) = 0x00) + 64 (SHA-512(M))`.
pub const COMPOSITE_MESSAGE_REPRESENTATIVE_LEN: usize =
    COMPOSITE_PREFIX.len() + COMPOSITE_LABEL.len() + 1 + 64;

/// Builds the RFC 10073 message representative `M'` for `id-MLDSA65-ECDSA-P256-SHA512`
/// with empty external context:
/// `M' = Prefix || Label || 0x00 || SHA-512(message)`.
pub fn composite_message_representative(
    message: &[u8],
) -> [u8; COMPOSITE_MESSAGE_REPRESENTATIVE_LEN] {
    let prehash = digest::digest(&SHA512, message);
    let mut m_prime = [0u8; COMPOSITE_MESSAGE_REPRESENTATIVE_LEN];
    let mut offset = 0;
    m_prime[offset..offset + COMPOSITE_PREFIX.len()].copy_from_slice(COMPOSITE_PREFIX);
    offset += COMPOSITE_PREFIX.len();
    m_prime[offset..offset + COMPOSITE_LABEL.len()].copy_from_slice(COMPOSITE_LABEL);
    offset += COMPOSITE_LABEL.len();
    m_prime[offset] = 0x00; // len(ctx) = 0 for empty external context
    offset += 1;
    m_prime[offset..].copy_from_slice(prehash.as_ref());
    m_prime
}

/// Why a signature failed to verify against a decoded [`CanonicalIdentity`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyError {
    /// The presented TLS signature scheme did not match the identity's single allowed scheme.
    SchemeMismatch {
        expected: TlsSignatureScheme,
        actual: u16,
    },
    /// The signature byte length fell outside the exact bounds for the identity's algorithm.
    InvalidSignatureLength {
        expected_min: usize,
        expected_max: usize,
        actual: usize,
    },
    /// The signature structure was malformed (for example, a non-strict DER ECDSA half).
    MalformedSignature,
    /// Cryptographic verification of one or both required signature components failed.
    SignatureVerificationFailed,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SchemeMismatch { expected, actual } => write!(
                f,
                "TLS signature scheme mismatch: expected 0x{:04x}, got 0x{actual:04x}",
                expected.to_u16()
            ),
            Self::InvalidSignatureLength {
                expected_min,
                expected_max,
                actual,
            } if expected_min == expected_max => write!(
                f,
                "invalid signature length: expected {expected_min} bytes, got {actual}"
            ),
            Self::InvalidSignatureLength {
                expected_min,
                expected_max,
                actual,
            } => write!(
                f,
                "invalid signature length: expected {expected_min}..={expected_max} bytes, got {actual}"
            ),
            Self::MalformedSignature => f.write_str("signature encoding is malformed"),
            Self::SignatureVerificationFailed => f.write_str("signature verification failed"),
        }
    }
}

impl std::error::Error for VerifyError {}

/// Outcome of decoding, pinning, and verifying a canonical identity proof,
/// cleanly separating the four failure classes required by the specification:
/// unsupported identity, damaged input, wrong pin, and failed proof.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthError {
    /// The identity uses an unknown format, strategy, algorithm, or combination.
    Unsupported(DecodeError),
    /// The identity bytes are structurally damaged, truncated, or non-canonical.
    Damaged(DecodeError),
    /// The identity is valid, but its full 32-byte fingerprint does not match the expected pin.
    WrongPin {
        expected: Fingerprint,
        actual: Fingerprint,
    },
    /// The identity and pin (if any) matched, but the cryptographic proof failed.
    FailedProof(VerifyError),
}

impl From<DecodeError> for AuthError {
    fn from(err: DecodeError) -> Self {
        if err.is_unsupported() {
            Self::Unsupported(err)
        } else {
            Self::Damaged(err)
        }
    }
}

impl From<VerifyError> for AuthError {
    fn from(err: VerifyError) -> Self {
        Self::FailedProof(err)
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(err) => write!(f, "unsupported identity: {err}"),
            Self::Damaged(err) => write!(f, "damaged identity: {err}"),
            Self::WrongPin { expected, actual } => {
                write!(f, "wrong identity pin: expected {expected}, got {actual}")
            }
            Self::FailedProof(err) => write!(f, "identity proof failed: {err}"),
        }
    }
}

impl std::error::Error for AuthError {}

impl CanonicalIdentity {
    /// Checks that this identity's full 32-byte fingerprint matches `expected`
    /// in constant time.
    pub fn check_pin(&self, expected: &Fingerprint) -> Result<(), AuthError> {
        let actual = self.fingerprint();
        if actual == *expected {
            Ok(())
        } else {
            Err(AuthError::WrongPin {
                expected: *expected,
                actual,
            })
        }
    }

    /// Verifies `signature` over `message` using the single scheme required by
    /// this identity. Never falls back to an alternate algorithm or single half.
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> Result<(), VerifyError> {
        match self.public_key_material() {
            PublicKeyMaterial::MlDsa87(pk) => verify_ml_dsa_87(pk, message, signature),
            PublicKeyMaterial::MlDsa65(pk) => verify_ml_dsa_65(pk, message, signature),
            PublicKeyMaterial::Composite {
                ml_dsa_65,
                p256_uncompressed,
            } => verify_composite(ml_dsa_65, p256_uncompressed, message, signature),
        }
    }

    /// Verifies `signature` over `message` after requiring that the TLS
    /// `SignatureScheme` wire value equals this identity's single allowed scheme.
    pub fn verify_with_tls_scheme(
        &self,
        tls_scheme: u16,
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), VerifyError> {
        let expected = self.tls_scheme();
        if tls_scheme != expected.to_u16() {
            return Err(VerifyError::SchemeMismatch {
                expected,
                actual: tls_scheme,
            });
        }
        self.verify(message, signature)
    }
}

/// Decodes canonical identity bytes, checks an optional expected pin before
/// verification, optionally checks the TLS signature scheme, and verifies the proof.
pub fn verify_canonical_identity(
    canonical_bytes: &[u8],
    expected_pin: Option<&Fingerprint>,
    tls_scheme: Option<u16>,
    message: &[u8],
    signature: &[u8],
) -> Result<CanonicalIdentity, AuthError> {
    let identity = CanonicalIdentity::from_bytes(canonical_bytes)?;
    if let Some(pin) = expected_pin {
        identity.check_pin(pin)?;
    }
    match tls_scheme {
        Some(scheme) => identity.verify_with_tls_scheme(scheme, message, signature)?,
        None => identity.verify(message, signature)?,
    }
    Ok(identity)
}

fn verify_ml_dsa_87(
    public_key: &[u8; 2592],
    message: &[u8],
    signature: &[u8],
) -> Result<(), VerifyError> {
    let sig_array: [u8; ML_DSA_87_SIGNATURE_LEN] =
        signature
            .try_into()
            .map_err(|_| VerifyError::InvalidSignatureLength {
                expected_min: ML_DSA_87_SIGNATURE_LEN,
                expected_max: ML_DSA_87_SIGNATURE_LEN,
                actual: signature.len(),
            })?;
    let vk = MLDSA87VerificationKey::new(*public_key);
    let sig = MLDSA87Signature::new(sig_array);
    ml_dsa_87::verify(&vk, message, b"", &sig).map_err(|_| VerifyError::SignatureVerificationFailed)
}

fn verify_ml_dsa_65(
    public_key: &[u8; 1952],
    message: &[u8],
    signature: &[u8],
) -> Result<(), VerifyError> {
    let sig_array: [u8; ML_DSA_65_SIGNATURE_LEN] =
        signature
            .try_into()
            .map_err(|_| VerifyError::InvalidSignatureLength {
                expected_min: ML_DSA_65_SIGNATURE_LEN,
                expected_max: ML_DSA_65_SIGNATURE_LEN,
                actual: signature.len(),
            })?;
    let vk = MLDSA65VerificationKey::new(*public_key);
    let sig = MLDSA65Signature::new(sig_array);
    ml_dsa_65::verify(&vk, message, b"", &sig).map_err(|_| VerifyError::SignatureVerificationFailed)
}

fn verify_composite(
    ml_dsa_65_pk: &[u8; 1952],
    p256_uncompressed: &[u8; 65],
    message: &[u8],
    signature: &[u8],
) -> Result<(), VerifyError> {
    if signature.len() < COMPOSITE_SIGNATURE_MIN_LEN
        || signature.len() > COMPOSITE_SIGNATURE_MAX_LEN
    {
        return Err(VerifyError::InvalidSignatureLength {
            expected_min: COMPOSITE_SIGNATURE_MIN_LEN,
            expected_max: COMPOSITE_SIGNATURE_MAX_LEN,
            actual: signature.len(),
        });
    }
    let (mldsa_bytes, ecdsa_der) = signature.split_at(ML_DSA_65_SIGNATURE_LEN);
    if !validate_strict_der_ecdsa_p256_signature(ecdsa_der) {
        return Err(VerifyError::MalformedSignature);
    }

    let m_prime = composite_message_representative(message);

    let mldsa_sig_array: [u8; ML_DSA_65_SIGNATURE_LEN] =
        mldsa_bytes.try_into().expect("split at 3309");
    let vk = MLDSA65VerificationKey::new(*ml_dsa_65_pk);
    let mldsa_sig = MLDSA65Signature::new(mldsa_sig_array);

    let mldsa_ok = ml_dsa_65::verify(&vk, &m_prime, COMPOSITE_LABEL, &mldsa_sig).is_ok();
    let ecdsa_ok = UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, p256_uncompressed)
        .verify(&m_prime, ecdsa_der)
        .is_ok();

    if mldsa_ok && ecdsa_ok {
        Ok(())
    } else {
        Err(VerifyError::SignatureVerificationFailed)
    }
}
