//! Opaque, iOS-safe identity signing interface, software ML-DSA-65 and ML-DSA-87
//! signers, hardware callback signer, and RFC 10073 composite signer (ADR-0115/0116).
//!
//! Private key material never crosses [`Signer`] or [`IdentitySigner`], so a
//! hardware-backed key (Apple Secure Enclave, TPM, or a Swift UniFFI callback)
//! and a software-backed key present the exact same opaque signing surface.

use std::{fmt, sync::Arc, time::Instant};

use libcrux_ml_dsa::{
    KEY_GENERATION_RANDOMNESS_SIZE, SIGNING_RANDOMNESS_SIZE,
    ml_dsa_65::{self, MLDSA65SigningKey},
    ml_dsa_87::{self, MLDSA87SigningKey},
};
use ring::rand::{SecureRandom, SystemRandom};
use zeroize::{Zeroize, Zeroizing};

use crate::{
    codec::{
        CanonicalIdentity, IdentityAlgorithm, IdentityKind, IdentityStrategy,
        ML_DSA_65_PUBLIC_KEY_LEN, ML_DSA_65_SIGNATURE_LEN, ML_DSA_87_PUBLIC_KEY_LEN,
        ML_DSA_87_SIGNATURE_LEN, TlsSignatureScheme,
    },
    fingerprint::Fingerprint,
    p256::{P256PublicKey, validate_strict_der_ecdsa_p256_signature},
    scheduler::{
        AttemptGuard, DEFAULT_SIGN_TIMEOUT, InvalidationListener, PendingSignature, SignContext,
        SignMetricsSnapshot,
    },
    verify::{COMPOSITE_LABEL, VerifyError, composite_message_representative},
};

/// Byte length of an ML-DSA key generation seed (FIPS 204 `xi`, 32 bytes).
pub const ML_DSA_SEED_LEN: usize = KEY_GENERATION_RANDOMNESS_SIZE;

/// Draws 32 uniform random seed bytes from the operating system CSPRNG.
pub fn generate_ml_dsa_seed() -> Result<Zeroizing<[u8; ML_DSA_SEED_LEN]>, SignError> {
    let mut seed = Zeroizing::new([0u8; ML_DSA_SEED_LEN]);
    SystemRandom::new()
        .fill(seed.as_mut())
        .map_err(|_| SignError::transient("OS cryptographic random source failed"))?;
    Ok(seed)
}

fn fill_signing_randomness() -> Result<Zeroizing<[u8; SIGNING_RANDOMNESS_SIZE]>, SignError> {
    let mut rnd = Zeroizing::new([0u8; SIGNING_RANDOMNESS_SIZE]);
    SystemRandom::new()
        .fill(rnd.as_mut())
        .map_err(|_| SignError::transient("OS cryptographic random source failed"))?;
    Ok(rnd)
}

/// Why an identity signer refused or failed to sign.
///
/// Separates transient failures (device locked, timeout, busy — caller may retry)
/// from permanent failures (invalidated, missing, or corrupt key — caller must
/// invalidate the loaded identity).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignError {
    /// Temporary refusal or unavailability; retrying may succeed.
    Transient(String),
    /// Permanent failure; the loaded identity is no longer usable.
    Permanent(String),
}

impl SignError {
    /// Constructs a transient signing error.
    pub fn transient(message: impl Into<String>) -> Self {
        Self::Transient(message.into())
    }

    /// Constructs a permanent signing error.
    pub fn permanent(message: impl Into<String>) -> Self {
        Self::Permanent(message.into())
    }

    /// Returns `true` if this error is transient and eligible for retry.
    pub const fn is_transient(&self) -> bool {
        matches!(self, Self::Transient(_))
    }

    /// Returns `true` if this error is permanent.
    pub const fn is_permanent(&self) -> bool {
        matches!(self, Self::Permanent(_))
    }

    /// The underlying diagnostic message.
    pub fn message(&self) -> &str {
        match self {
            Self::Transient(msg) | Self::Permanent(msg) => msg,
        }
    }
}

impl fmt::Display for SignError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for SignError {}

/// Why a local challenge self-check failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelfCheckError {
    /// The signer failed while signing the challenge.
    Sign(SignError),
    /// The signature produced by the signer failed verification against its own identity.
    Verify(VerifyError),
}

impl fmt::Display for SelfCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sign(err) => write!(f, "identity self-check signing failed: {err}"),
            Self::Verify(err) => write!(f, "identity self-check verification failed: {err}"),
        }
    }
}

impl std::error::Error for SelfCheckError {}

/// Opaque, iOS-safe signing interface for a single canonical identity.
///
/// Implementations never expose private key bytes through this trait. Every
/// signature matches [`CanonicalIdentity::algorithm`] and is verifiable with
/// [`CanonicalIdentity::verify`].
pub trait Signer: Send + Sync {
    /// The validated canonical public identity this signer proves.
    fn identity(&self) -> &CanonicalIdentity;

    /// Signs `message` with the scheme bound to [`Self::identity`].
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, SignError>;

    /// Signs `message` under `context` (origin class, enclosing deadline, and
    /// cooperative cancellation token).
    ///
    /// Default implementation checks cancellation and deadline before delegating
    /// to [`Self::sign`]. Scheduled signers enforce the full bounded capacity,
    /// reservation, fairness, deadline, and late-discard policy.
    fn sign_with_context(
        &self,
        message: &[u8],
        context: &SignContext,
    ) -> Result<Vec<u8>, SignError> {
        if context.cancel.is_cancelled() {
            return Err(SignError::transient("signing cancelled"));
        }
        if let Some(deadline) = context.enclosing_deadline
            && Instant::now() >= deadline
        {
            return Err(SignError::transient("signing deadline expired"));
        }
        self.sign(message)
    }

    /// Submits `message` under `context` and returns a [`PendingSignature`]
    /// that can be awaited asynchronously (without Tokio) or waited on
    /// synchronously.
    fn submit_with_context(
        &self,
        message: Vec<u8>,
        context: &SignContext,
    ) -> Result<PendingSignature, SignError> {
        let now = Instant::now();
        let default_deadline = now.checked_add(DEFAULT_SIGN_TIMEOUT).unwrap_or(now);
        let deadline = match context.enclosing_deadline {
            Some(enclosing) => enclosing.min(default_deadline),
            None => default_deadline,
        };
        let result = self.sign_with_context(&message, context);
        Ok(PendingSignature::ready(result, deadline))
    }

    /// Returns a secret-free snapshot of queue delays, outcomes, and worker
    /// occupancy when this signer is backed by a bounded signing scheduler.
    fn signing_metrics(&self) -> Option<SignMetricsSnapshot> {
        None
    }

    /// Registers a listener invoked immediately if a permanent signing failure
    /// invalidates the underlying loaded identity.
    fn register_invalidation_listener(&self, _listener: InvalidationListener) {}
}

/// An opaque, cheaply cloneable handle to any [`Signer`].
#[derive(Clone)]
pub struct IdentitySigner(Arc<dyn Signer>);

impl IdentitySigner {
    /// Wraps any [`Signer`] behind an opaque shared handle.
    pub fn new(signer: impl Signer + 'static) -> Self {
        Self(Arc::new(signer))
    }

    /// Wraps an existing `Arc<dyn Signer>`.
    pub fn from_arc(signer: Arc<dyn Signer>) -> Self {
        Self(signer)
    }

    /// The validated canonical public identity this signer proves.
    pub fn identity(&self) -> &CanonicalIdentity {
        self.0.identity()
    }

    /// The full 32-byte BLAKE3-256 fingerprint of this signer's identity.
    pub fn fingerprint(&self) -> Fingerprint {
        self.identity().fingerprint()
    }

    /// The declared strategy of this signer's identity.
    pub fn strategy(&self) -> IdentityStrategy {
        self.identity().strategy()
    }

    /// The algorithm of this signer's identity.
    pub fn algorithm(&self) -> IdentityAlgorithm {
        self.identity().algorithm()
    }

    /// The exact specification row of this signer's identity.
    pub fn kind(&self) -> IdentityKind {
        self.identity().kind()
    }

    /// The single TLS 1.3 signature scheme bound to this signer's identity.
    pub fn tls_scheme(&self) -> TlsSignatureScheme {
        self.identity().tls_scheme()
    }

    /// Signs `message` with this identity.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, SignError> {
        self.0.sign(message)
    }

    /// Signs `message` under explicit `context` (origin, enclosing deadline,
    /// and cancellation token).
    pub fn sign_with_context(
        &self,
        message: &[u8],
        context: &SignContext,
    ) -> Result<Vec<u8>, SignError> {
        self.0.sign_with_context(message, context)
    }

    /// Submits `message` under `context` without blocking the calling thread,
    /// returning a [`PendingSignature`] that implements [`std::future::Future`]
    /// and synchronous [`PendingSignature::wait`].
    pub fn submit_with_context(
        &self,
        message: Vec<u8>,
        context: &SignContext,
    ) -> Result<PendingSignature, SignError> {
        self.0.submit_with_context(message, context)
    }

    /// Secret-free queue delay, outcome, and worker measurements when backed by
    /// a [`crate::ScheduledSigner`].
    pub fn signing_metrics(&self) -> Option<SignMetricsSnapshot> {
        self.0.signing_metrics()
    }

    /// Registers a listener notified immediately upon permanent signing
    /// invalidation.
    pub fn register_invalidation_listener(&self, listener: InvalidationListener) {
        self.0.register_invalidation_listener(listener);
    }

    /// Signs `challenge` and verifies the resulting signature against `self.identity()`.
    ///
    /// Used on probe, creation, and load to confirm every required component
    /// (including both halves of a hybrid identity) is genuinely usable.
    pub fn self_check(&self, challenge: &[u8]) -> Result<(), SelfCheckError> {
        let signature = self.sign(challenge).map_err(SelfCheckError::Sign)?;
        self.identity()
            .verify(challenge, &signature)
            .map_err(SelfCheckError::Verify)
    }
}

impl fmt::Debug for IdentitySigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdentitySigner")
            .field("strategy", &self.strategy())
            .field("algorithm", &self.algorithm())
            .field("fingerprint", &self.fingerprint())
            .finish()
    }
}

/// Wrapper around `MLDSA65SigningKey` that wipes its key bytes on drop
/// (`libcrux-ml-dsa` does not zeroize signing keys automatically).
struct ZeroizedMlDsa65SigningKey(MLDSA65SigningKey);

impl Drop for ZeroizedMlDsa65SigningKey {
    fn drop(&mut self) {
        self.0.as_mut_slice().zeroize();
    }
}

/// Wrapper around `MLDSA87SigningKey` that wipes its key bytes on drop.
struct ZeroizedMlDsa87SigningKey(MLDSA87SigningKey);

impl Drop for ZeroizedMlDsa87SigningKey {
    fn drop(&mut self) {
        self.0.as_mut_slice().zeroize();
    }
}

/// Software FIPS 204 ML-DSA-65 signer backed by `libcrux-ml-dsa`.
///
/// Standalone software ML-DSA-65 is not an allowed canonical identity row on its
/// own; this type serves as the software post-quantum component of a
/// [`CompositeSigner`] (`02 hybrid`) and for testing.
pub struct SoftwareMlDsa65Signer {
    signing_key: ZeroizedMlDsa65SigningKey,
    public_key: [u8; ML_DSA_65_PUBLIC_KEY_LEN],
}

impl SoftwareMlDsa65Signer {
    /// Derives an ML-DSA-65 key pair deterministically from a 32-byte FIPS 204 seed.
    pub fn from_seed(seed: &[u8; ML_DSA_SEED_LEN]) -> Self {
        let mut seed_copy = Zeroizing::new(*seed);
        let pair = ml_dsa_65::generate_key_pair(*seed_copy);
        seed_copy.zeroize();
        let public_key = *pair.verification_key.as_ref();
        Self {
            signing_key: ZeroizedMlDsa65SigningKey(pair.signing_key),
            public_key,
        }
    }

    /// Generates a fresh ML-DSA-65 key pair and returns the signer along with
    /// its zeroizing 32-byte seed for durable storage.
    pub fn generate() -> Result<(Self, Zeroizing<[u8; ML_DSA_SEED_LEN]>), SignError> {
        let seed = generate_ml_dsa_seed()?;
        let signer = Self::from_seed(&seed);
        Ok((signer, seed))
    }

    /// The raw 1952-byte FIPS 204 ML-DSA-65 public key.
    pub const fn public_key_bytes(&self) -> &[u8; ML_DSA_65_PUBLIC_KEY_LEN] {
        &self.public_key
    }

    /// Produces a hedged ML-DSA-65 signature over `message` with domain `context`.
    pub fn sign_with_context(
        &self,
        message: &[u8],
        context: &[u8],
    ) -> Result<[u8; ML_DSA_65_SIGNATURE_LEN], SignError> {
        let mut rnd = fill_signing_randomness()?;
        let sig = ml_dsa_65::sign(&self.signing_key.0, message, context, *rnd)
            .map_err(|err| SignError::permanent(format!("ML-DSA-65 signing failed: {err:?}")))?;
        rnd.zeroize();
        Ok(*sig.as_ref())
    }

    /// Produces a hedged pure ML-DSA-65 signature with empty context (`b""`).
    pub fn sign_pure(&self, message: &[u8]) -> Result<[u8; ML_DSA_65_SIGNATURE_LEN], SignError> {
        self.sign_with_context(message, b"")
    }

    /// Test-only deterministic ML-DSA-65 signing (`rnd = 0^32`) for vector cross-checks.
    #[cfg(any(test, feature = "test-support"))]
    pub fn sign_deterministic_with_context(
        &self,
        message: &[u8],
        context: &[u8],
    ) -> Result<[u8; ML_DSA_65_SIGNATURE_LEN], SignError> {
        let sig = ml_dsa_65::sign(
            &self.signing_key.0,
            message,
            context,
            [0u8; SIGNING_RANDOMNESS_SIZE],
        )
        .map_err(|err| SignError::permanent(format!("ML-DSA-65 signing failed: {err:?}")))?;
        Ok(*sig.as_ref())
    }
}

impl fmt::Debug for SoftwareMlDsa65Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SoftwareMlDsa65Signer")
            .field("algorithm", &IdentityAlgorithm::MlDsa65)
            .finish_non_exhaustive()
    }
}

/// Software FIPS 204 ML-DSA-87 signer backed by `libcrux-ml-dsa`.
///
/// Implements [`Signer`] for the `03 software` + ML-DSA-87 canonical row.
pub struct SoftwareMlDsa87Signer {
    signing_key: ZeroizedMlDsa87SigningKey,
    public_key: [u8; ML_DSA_87_PUBLIC_KEY_LEN],
    identity: CanonicalIdentity,
}

impl SoftwareMlDsa87Signer {
    /// Derives a `03 software` ML-DSA-87 key pair deterministically from a 32-byte FIPS 204 seed.
    pub fn from_seed(seed: &[u8; ML_DSA_SEED_LEN]) -> Self {
        let mut seed_copy = Zeroizing::new(*seed);
        let pair = ml_dsa_87::generate_key_pair(*seed_copy);
        seed_copy.zeroize();
        let public_key = *pair.verification_key.as_ref();
        let identity = CanonicalIdentity::software_ml_dsa_87(&public_key);
        Self {
            signing_key: ZeroizedMlDsa87SigningKey(pair.signing_key),
            public_key,
            identity,
        }
    }

    /// Generates a fresh `03 software` ML-DSA-87 key pair and returns the signer
    /// along with its zeroizing 32-byte seed for durable storage.
    pub fn generate() -> Result<(Self, Zeroizing<[u8; ML_DSA_SEED_LEN]>), SignError> {
        let seed = generate_ml_dsa_seed()?;
        let signer = Self::from_seed(&seed);
        Ok((signer, seed))
    }

    /// The raw 2592-byte FIPS 204 ML-DSA-87 public key.
    pub const fn public_key_bytes(&self) -> &[u8; ML_DSA_87_PUBLIC_KEY_LEN] {
        &self.public_key
    }

    /// Produces a hedged ML-DSA-87 signature over `message` with domain `context`.
    pub fn sign_with_context(
        &self,
        message: &[u8],
        context: &[u8],
    ) -> Result<[u8; ML_DSA_87_SIGNATURE_LEN], SignError> {
        let mut rnd = fill_signing_randomness()?;
        let sig = ml_dsa_87::sign(&self.signing_key.0, message, context, *rnd)
            .map_err(|err| SignError::permanent(format!("ML-DSA-87 signing failed: {err:?}")))?;
        rnd.zeroize();
        Ok(*sig.as_ref())
    }

    /// Produces a hedged pure ML-DSA-87 signature with empty context (`b""`).
    pub fn sign_pure(&self, message: &[u8]) -> Result<[u8; ML_DSA_87_SIGNATURE_LEN], SignError> {
        self.sign_with_context(message, b"")
    }

    /// Test-only deterministic ML-DSA-87 signing (`rnd = 0^32`) for vector cross-checks.
    #[cfg(any(test, feature = "test-support"))]
    pub fn sign_deterministic_with_context(
        &self,
        message: &[u8],
        context: &[u8],
    ) -> Result<[u8; ML_DSA_87_SIGNATURE_LEN], SignError> {
        let sig = ml_dsa_87::sign(
            &self.signing_key.0,
            message,
            context,
            [0u8; SIGNING_RANDOMNESS_SIZE],
        )
        .map_err(|err| SignError::permanent(format!("ML-DSA-87 signing failed: {err:?}")))?;
        Ok(*sig.as_ref())
    }
}

impl Signer for SoftwareMlDsa87Signer {
    fn identity(&self) -> &CanonicalIdentity {
        &self.identity
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, SignError> {
        Ok(self.sign_pure(message)?.to_vec())
    }
}

impl fmt::Debug for SoftwareMlDsa87Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SoftwareMlDsa87Signer")
            .field("fingerprint", &self.identity.fingerprint())
            .finish()
    }
}

/// Callback signature type for hardware-backed P-256 ECDSA-SHA256 signing.
type HardwareSignCallback = Box<dyn Fn(&[u8]) -> Result<Vec<u8>, SignError> + Send + Sync>;

/// RFC 10073 `id-MLDSA65-ECDSA-P256-SHA512` composite signer (`02 hybrid`),
/// combining a [`SoftwareMlDsa65Signer`] with an opaque hardware P-256 callback.
///
/// The hardware callback receives the 130-byte RFC 10073 message representative
/// `M' = Prefix || Label || 0x00 || SHA-512(message)` and must return a strict
/// DER `ECDSA-Sig-Value` signed with `ecdsa-with-SHA256`.
pub struct CompositeSigner {
    ml_dsa_65: SoftwareMlDsa65Signer,
    p256_sign: HardwareSignCallback,
    identity: CanonicalIdentity,
}

impl CompositeSigner {
    /// Builds a `02 hybrid` composite signer from a software ML-DSA-65 signer,
    /// the hardware key's validated P-256 public key, and its signing callback.
    pub fn new(
        ml_dsa_65: SoftwareMlDsa65Signer,
        p256_public_key: P256PublicKey,
        p256_sign: impl Fn(&[u8]) -> Result<Vec<u8>, SignError> + Send + Sync + 'static,
    ) -> Self {
        let identity = CanonicalIdentity::hybrid(ml_dsa_65.public_key_bytes(), p256_public_key);
        Self {
            ml_dsa_65,
            p256_sign: Box::new(p256_sign),
            identity,
        }
    }

    /// Signs both halves of the RFC 10073 composite proof as one unit,
    /// checking `guard` before the hardware P-256 call and again before the
    /// software ML-DSA-65 half so cancelled or expired jobs stop immediately.
    pub fn sign_with_guard(
        &self,
        message: &[u8],
        guard: &AttemptGuard,
    ) -> Result<Vec<u8>, SignError> {
        guard.check()?;
        let m_prime = composite_message_representative(message);
        // Call hardware first so transient locks/refusals fail fast before software signing.
        let ecdsa_der = (self.p256_sign)(&m_prime)?;
        if !validate_strict_der_ecdsa_p256_signature(&ecdsa_der) {
            return Err(SignError::permanent(
                "hardware P-256 signer returned a non-canonical or malformed DER ECDSA signature",
            ));
        }
        guard.check()?;
        let mldsa_sig = self
            .ml_dsa_65
            .sign_with_context(&m_prime, COMPOSITE_LABEL)?;

        let mut combined = Vec::with_capacity(ML_DSA_65_SIGNATURE_LEN + ecdsa_der.len());
        combined.extend_from_slice(&mldsa_sig);
        combined.extend_from_slice(&ecdsa_der);
        Ok(combined)
    }
}

impl Signer for CompositeSigner {
    fn identity(&self) -> &CanonicalIdentity {
        &self.identity
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, SignError> {
        let m_prime = composite_message_representative(message);
        // Call hardware first so transient locks/refusals fail fast before software signing.
        let ecdsa_der = (self.p256_sign)(&m_prime)?;
        if !validate_strict_der_ecdsa_p256_signature(&ecdsa_der) {
            return Err(SignError::permanent(
                "hardware P-256 signer returned a non-canonical or malformed DER ECDSA signature",
            ));
        }
        let mldsa_sig = self
            .ml_dsa_65
            .sign_with_context(&m_prime, COMPOSITE_LABEL)?;

        let mut combined = Vec::with_capacity(ML_DSA_65_SIGNATURE_LEN + ecdsa_der.len());
        combined.extend_from_slice(&mldsa_sig);
        combined.extend_from_slice(&ecdsa_der);
        Ok(combined)
    }
}

impl fmt::Debug for CompositeSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompositeSigner")
            .field("fingerprint", &self.identity.fingerprint())
            .finish()
    }
}

/// Opaque callback-backed [`Signer`] for any canonical identity whose private
/// key resides outside Rust (such as Apple Secure Enclave ML-DSA-87 / ML-DSA-65
/// via Swift CryptoKit or UniFFI).
pub struct CallbackSigner {
    identity: CanonicalIdentity,
    sign: HardwareSignCallback,
}

impl CallbackSigner {
    /// Wraps a validated `identity` and its external signing callback.
    pub fn new(
        identity: CanonicalIdentity,
        sign: impl Fn(&[u8]) -> Result<Vec<u8>, SignError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            identity,
            sign: Box::new(sign),
        }
    }
}

impl Signer for CallbackSigner {
    fn identity(&self) -> &CanonicalIdentity {
        &self.identity
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, SignError> {
        let signature = (self.sign)(message)?;
        let (min_len, max_len) = self.identity.algorithm().signature_len_bounds();
        if signature.len() < min_len || signature.len() > max_len {
            return Err(SignError::permanent(format!(
                "callback signer returned {} signature bytes, expected {}..={}",
                signature.len(),
                min_len,
                max_len
            )));
        }
        if self.identity.kind() == IdentityKind::HybridMlDsa65EcdsaP256Sha512
            && !validate_strict_der_ecdsa_p256_signature(&signature[ML_DSA_65_SIGNATURE_LEN..])
        {
            return Err(SignError::permanent(
                "callback signer returned a non-canonical or malformed DER ECDSA tail",
            ));
        }
        Ok(signature)
    }
}

impl fmt::Debug for CallbackSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallbackSigner")
            .field("strategy", &self.identity.strategy())
            .field("algorithm", &self.identity.algorithm())
            .field("fingerprint", &self.identity.fingerprint())
            .finish()
    }
}
