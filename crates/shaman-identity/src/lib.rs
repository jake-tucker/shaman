//! Canonical post-quantum identities, BLAKE3-256 fingerprints, signature
//! verification, and opaque iOS-safe signers shared by `shaman-pairing`,
//! `shaman-relay-protocol`, and `shaman-thin-client` (ADR-0115, ADR-0116).
//!
//! # Canonical Identity Format
//!
//! Canonical bytes are `0x01 || strategy || DER SubjectPublicKeyInfo`:
//! - `0x01` hardware + ML-DSA-87 (RFC 9881, TLS `0x0906`, 4,627-byte signature)
//! - `0x01` hardware + ML-DSA-65 (RFC 9881, TLS `0x0905`, 3,309-byte signature)
//! - `0x02` hybrid + `id-MLDSA65-ECDSA-P256-SHA512` (RFC 10073, TLS `0xFE45`,
//!   3,309-byte ML-DSA-65 signature followed by one strict DER ECDSA-P256
//!   signature, at most 3,381 bytes total)
//! - `0x03` software + ML-DSA-87 (RFC 9881, TLS `0x0906`, 4,627-byte signature)
//!
//! Fingerprints are the full 32 bytes of BLAKE3 derive-key with exact UTF-8
//! context `"Shaman identity fingerprint v1"` over those canonical bytes.

pub mod apple_envelope;
pub mod codec;
pub mod fingerprint;
pub mod p256;
pub mod scheduler;
pub mod signer;
pub mod verify;

#[cfg(any(test, feature = "test-support"))]
pub mod testing;

#[cfg(test)]
mod scheduler_tests;
#[cfg(test)]
mod tests;

pub use apple_envelope::{
    APPLE_ENVELOPE_CHECKSUM_LEN, APPLE_ENVELOPE_FORMAT_V1, APPLE_ENVELOPE_HEADER_LEN,
    APPLE_ENVELOPE_MAGIC, AppleEnvelopeAlgorithm, AppleEnvelopeError, AppleKeyEnvelope,
};
pub use codec::{
    COMPOSITE_CANONICAL_LEN, COMPOSITE_PUBLIC_KEY_LEN, COMPOSITE_SIGNATURE_MAX_LEN,
    COMPOSITE_SIGNATURE_MIN_LEN, COMPOSITE_SPKI_LEN, CanonicalIdentity, DamageReason, DecodeError,
    FORMAT_V1, IdentityAlgorithm, IdentityKind, IdentityStrategy, MAX_CANONICAL_IDENTITY_LEN,
    ML_DSA_65_CANONICAL_LEN, ML_DSA_65_PUBLIC_KEY_LEN, ML_DSA_65_SIGNATURE_LEN, ML_DSA_65_SPKI_LEN,
    ML_DSA_87_CANONICAL_LEN, ML_DSA_87_PUBLIC_KEY_LEN, ML_DSA_87_SIGNATURE_LEN, ML_DSA_87_SPKI_LEN,
    PublicKeyMaterial, TlsSignatureScheme, encode_composite_spki, encode_ml_dsa_65_spki,
    encode_ml_dsa_87_spki,
};
pub use fingerprint::{
    FINGERPRINT_CONTEXT, FINGERPRINT_HEX_LEN, FINGERPRINT_LEN, Fingerprint, FingerprintError,
};
pub use p256::{
    P256_ECDSA_MAX_DER_LEN, P256_ECDSA_MIN_DER_LEN, P256_SPKI_LEN, P256_UNCOMPRESSED_POINT_LEN,
    P256PointError, P256PublicKey,
};
#[cfg(any(test, feature = "test-support"))]
pub use scheduler::FakeSigningClock;
pub use scheduler::{
    AttemptGuard, CancelRegistration, ClassMetricsSnapshot, DEFAULT_BUSY_ATTEMPTS,
    DEFAULT_BUSY_BACKOFF, DEFAULT_SIGN_TIMEOUT, DeadlineRegistration, HardwareSigningJob,
    InvalidationListener, JobFailure, LOCAL_RESERVED_SLOTS, LOCAL_TO_INBOUND_SERVICE_RATIO,
    MAX_DEFAULT_SOFTWARE_WORKERS, MAX_WAITING_SIGNATURES, PendingSignature, ScheduledSigner,
    SignCancelToken, SignContext, SignMeasurement, SignMetricsSnapshot, SignObserver, SignOrigin,
    SignOutcome, SigningClock, SigningSchedulerConfig, SoftwareSigningJob, SystemSigningClock,
    current_sign_context, default_software_workers, with_sign_context,
};
pub use signer::{
    CallbackSigner, CompositeSigner, IdentitySigner, ML_DSA_SEED_LEN, SelfCheckError, SignError,
    Signer, SoftwareMlDsa65Signer, SoftwareMlDsa87Signer, generate_ml_dsa_seed,
};
pub use verify::{
    AuthError, COMPOSITE_LABEL, COMPOSITE_MESSAGE_REPRESENTATIVE_LEN, COMPOSITE_PREFIX,
    VerifyError, composite_message_representative, verify_canonical_identity,
};
