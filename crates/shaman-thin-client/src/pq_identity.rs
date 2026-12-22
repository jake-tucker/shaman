//! Post-quantum phone identity custody for `shaman-thin-client` (ADR-0115, ADR-0116,
//! Spec #1130, #1118, #1134).
//!
//! A phone never serves and never chooses hybrid or software storage:
//! - On first use, automatically tries Secure Enclave ML-DSA-87, descending to
//!   ML-DSA-65 **only** on confirmed lack of support (`AlgorithmUnsupported`).
//!   Locks, unavailability, timeouts, or ambiguous failures stop without
//!   descending or mutating state.
//! - Wraps every opaque Secure Enclave `dataRepresentation` blob in
//!   [`AppleKeyEnvelope`] before storing it in the iOS Keychain, and validates
//!   magic, format, reserved bytes, length, internal BLAKE3 checksum, record
//!   checksum, and expected algorithm **before** invoking Swift's CryptoKit
//!   initializer.
//! - Verifies the loaded whole 32-byte BLAKE3-256 fingerprint and signs +
//!   verifies a fresh 32-byte local challenge on creation, load, and replacement
//!   preparation.
//! - On confirmed loss or refusal, preserves all existing remotes, relay logins,
//!   drafts, and the device name until explicit recovery prepares and verifies a
//!   replacement successfully, then keeps the device name and clears remotes,
//!   relay logins, and drafts before committing the new record.

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
};

use serde::{Deserialize, Serialize};
use shaman_identity::{
    AppleEnvelopeAlgorithm, AppleEnvelopeError, AppleKeyEnvelope, AttemptGuard, CanonicalIdentity,
    FORMAT_V1, Fingerprint, HardwareSigningJob, IdentitySigner, InvalidationListener, JobFailure,
    ML_DSA_65_PUBLIC_KEY_LEN, ML_DSA_87_PUBLIC_KEY_LEN, PendingSignature, ScheduledSigner,
    SelfCheckError, SignContext, SignError as IdentitySignError, SignMetricsSnapshot, Signer,
    SigningSchedulerConfig, current_sign_context, generate_ml_dsa_seed,
};
use shaman_pairing::{Identity, IdentityMaterial, PairingFailure, relay::RELAYS_FILE};
use shaman_protocol::SessionErrorCode;

use crate::{
    device::{DeviceRecord, RECORD_FILE, Records},
    pq_migration::LegacyPhoneKeyDeleter,
};

/// Persisted post-quantum phone identity record in the core's directory.
pub const PHONE_IDENTITY_FILE: &str = "phone-identity.json";

/// Domain prefix prepended to 32 random bytes for every fresh local phone challenge.
const LOCAL_CHALLENGE_PREFIX: &[u8] = b"shaman-phone-identity-local-check-v1\0";

/// User-facing message required when a saved identity uses an unrecognised
/// format, strategy, or algorithm (Spec #1130, #1123).
pub const UNKNOWN_PHONE_IDENTITY_MESSAGE: &str =
    "Update Shaman on this machine to recognise this identity.";

/// Persistent warning surfaced whenever a phone replaces or recovers its
/// identity (ADR-0116, Spec #1130, #1116).
pub const PHONE_LINGERING_AUTHORITY_WARNING: &str = "Servers and relays that were previously \
     paired or signed in with this phone can retain old peer and relay login entries \
     indefinitely. Making a fresh pairing or logging in again under a new fingerprint does not \
     revoke those old records, and anyone able to prove the old identity can still exercise \
     remaining trust there. If you suspect compromise, remove surviving old peer and relay login \
     entries on those servers and relays.";

/// Algorithms permitted on an iPhone: hardware Secure Enclave ML-DSA only.
///
/// The phone never serves and never chooses hybrid or software-only storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize, uniffi::Enum)]
pub enum PhoneKeyAlgorithm {
    #[serde(rename = "ml_dsa_87")]
    MlDsa87,
    #[serde(rename = "ml_dsa_65")]
    MlDsa65,
}

impl PhoneKeyAlgorithm {
    const fn envelope_algorithm(self) -> AppleEnvelopeAlgorithm {
        match self {
            Self::MlDsa87 => AppleEnvelopeAlgorithm::MlDsa87,
            Self::MlDsa65 => AppleEnvelopeAlgorithm::MlDsa65,
        }
    }

    const fn display_name(self) -> &'static str {
        match self {
            Self::MlDsa87 => "ML-DSA-87",
            Self::MlDsa65 => "ML-DSA-65",
        }
    }

    fn canonical_identity(self, raw_public_key: &[u8]) -> Result<CanonicalIdentity, String> {
        match self {
            Self::MlDsa87 => {
                let bytes: [u8; ML_DSA_87_PUBLIC_KEY_LEN] =
                    raw_public_key.try_into().map_err(|_| {
                        format!(
                            "expected {ML_DSA_87_PUBLIC_KEY_LEN}-byte ML-DSA-87 public key, got {}",
                            raw_public_key.len()
                        )
                    })?;
                Ok(CanonicalIdentity::hardware_ml_dsa_87(&bytes))
            }
            Self::MlDsa65 => {
                let bytes: [u8; ML_DSA_65_PUBLIC_KEY_LEN] =
                    raw_public_key.try_into().map_err(|_| {
                        format!(
                            "expected {ML_DSA_65_PUBLIC_KEY_LEN}-byte ML-DSA-65 public key, got {}",
                            raw_public_key.len()
                        )
                    })?;
                Ok(CanonicalIdentity::hardware_ml_dsa_65(&bytes))
            }
        }
    }
}

/// Output of creating a new Secure Enclave key through [`PhoneEnclaveBridge`].
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct PhoneCreatedKey {
    /// Opaque CryptoKit `dataRepresentation` blob (to be wrapped in [`AppleKeyEnvelope`]).
    pub raw_blob: Vec<u8>,
    /// Raw FIPS 204 public key bytes (2592 bytes for ML-DSA-87, 1952 bytes for ML-DSA-65).
    pub raw_public_key: Vec<u8>,
}

/// Structured error returned by the Swift CryptoKit Secure Enclave bridge.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Error)]
pub enum PhoneEnclaveError {
    /// Device has no Secure Enclave.
    Unavailable { message: String },
    /// Confirmed lack of OS or chip support for the requested ML-DSA parameter set.
    AlgorithmUnsupported { message: String },
    /// Chip permanently refused the key (`CryptoTokenKit -3/-10`, `AKSError -536362989`).
    PermanentChipRefusal { message: String },
    /// Device is locked or authentication is needed (`CryptoTokenKit -9`,
    /// `errSecInteractionNotAllowed`, `LAError.notInteractive`).
    AuthOrLock { message: String },
    /// Unexpected or ambiguous failure (never justifies silent descent or data loss).
    Other { message: String },
}

impl From<uniffi::UnexpectedUniFFICallbackError> for PhoneEnclaveError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Other {
            message: error.reason,
        }
    }
}

impl fmt::Display for PhoneEnclaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable { message }
            | Self::AlgorithmUnsupported { message }
            | Self::PermanentChipRefusal { message }
            | Self::AuthOrLock { message }
            | Self::Other { message } => f.write_str(message),
        }
    }
}

impl std::error::Error for PhoneEnclaveError {}

/// An opened Secure Enclave key handle held on the Swift side.
#[uniffi::export(with_foreign)]
pub trait PhoneEnclaveKey: Send + Sync {
    /// Raw FIPS 204 public key bytes (2592B for ML-DSA-87, 1952B for ML-DSA-65).
    fn raw_public_key(&self) -> Vec<u8>;

    /// Pure ML-DSA signature over `message` with empty context (4627B or 3309B).
    fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, PhoneEnclaveError>;
}

/// Swift CryptoKit Secure Enclave bridge invoked by [`PhoneIdentityCustody`].
///
/// Rust validates [`AppleKeyEnvelope`] format, algorithm tag, and BLAKE3
/// checksum against `phone-identity.json` **before** calling [`Self::open_key`].
#[uniffi::export(with_foreign)]
pub trait PhoneEnclaveBridge: Send + Sync {
    /// Whether this device has a Secure Enclave (`SecureEnclave.isAvailable`).
    fn is_available(&self) -> bool;

    /// Whether this device and OS support `algorithm` in the Secure Enclave.
    fn supports_algorithm(&self, algorithm: PhoneKeyAlgorithm) -> bool;

    /// Creates a new Secure Enclave key for `algorithm` with
    /// `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` and `[.privateKeyUsage]`.
    fn create_key(
        &self,
        algorithm: PhoneKeyAlgorithm,
    ) -> Result<PhoneCreatedKey, PhoneEnclaveError>;

    /// Opens a validated raw CryptoKit `dataRepresentation` blob with the exact
    /// initializer for `algorithm`. MUST ONLY be called after `AppleKeyEnvelope`
    /// validation succeeds.
    fn open_key(
        &self,
        algorithm: PhoneKeyAlgorithm,
        raw_blob: Vec<u8>,
    ) -> Result<Arc<dyn PhoneEnclaveKey>, PhoneEnclaveError>;
}

/// Structured error returned by the iOS Keychain blob store.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Error)]
pub enum PhoneStoreError {
    /// Keychain is locked or interaction is not allowed (retryable, preserves all data).
    Locked { message: String },
    /// Other Keychain failure (retryable, preserves all data).
    Failed { message: String },
}

impl From<uniffi::UnexpectedUniFFICallbackError> for PhoneStoreError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Failed {
            message: error.reason,
        }
    }
}

impl fmt::Display for PhoneStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Locked { message } | Self::Failed { message } => f.write_str(message),
        }
    }
}

impl std::error::Error for PhoneStoreError {}

/// Keychain persistence seam for enveloped Secure Enclave blobs on iOS.
#[uniffi::export(with_foreign)]
pub trait PhoneBlobStore: Send + Sync {
    /// Reads the enveloped blob under `item_account`, or `None` when absent.
    fn read_blob(&self, item_account: String) -> Result<Option<Vec<u8>>, PhoneStoreError>;

    /// Stores `envelope_bytes` under `item_account` (accessible after first unlock,
    /// this device only, never synced).
    fn write_blob(
        &self,
        item_account: String,
        envelope_bytes: Vec<u8>,
    ) -> Result<(), PhoneStoreError>;

    /// Removes `item_account` if present.
    fn delete_blob(&self, item_account: String) -> Result<(), PhoneStoreError>;
}

/// Structured failure returned by [`PhoneIdentityCustody`] operations.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Error)]
pub enum PhoneCustodyError {
    /// Confirmed permanent loss, chip refusal, missing Keychain item beside a
    /// persisted record, damaged/swapped envelope, pin mismatch, or failed
    /// local challenge. Preserves all relationships and drafts until explicit recovery.
    PermanentLoss { message: String },
    /// Temporary or recoverable failure (Keychain or Enclave locked, lost OS
    /// support, timeout, or ambiguous error). Preserves all state; retry later.
    Blocked { message: String },
    /// Neither Secure Enclave ML-DSA-87 nor ML-DSA-65 is supported on this phone;
    /// stops with no hybrid or software fallback.
    UnsupportedHardware { message: String },
    /// Saved `phone-identity.json` uses a newer format, strategy, or algorithm;
    /// preserves saved state.
    UnsupportedIdentity { message: String },
    /// Local filesystem persistence failed while leaving existing state intact.
    Persistence { message: String },
}

impl fmt::Display for PhoneCustodyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PermanentLoss { message }
            | Self::Blocked { message }
            | Self::UnsupportedHardware { message }
            | Self::UnsupportedIdentity { message }
            | Self::Persistence { message } => f.write_str(message),
        }
    }
}

impl std::error::Error for PhoneCustodyError {}

/// Strict persisted record written atomically to `phone-identity.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneIdentityRecord {
    pub format: u8,
    pub strategy: String,
    pub algorithm: PhoneKeyAlgorithm,
    pub fingerprint: String,
    pub keychain_account: String,
    pub envelope_checksum: String,
}

impl PhoneIdentityRecord {
    fn validate(&self) -> Result<Fingerprint, PhoneCustodyError> {
        if self.format != FORMAT_V1 {
            return Err(PhoneCustodyError::UnsupportedIdentity {
                message: UNKNOWN_PHONE_IDENTITY_MESSAGE.to_owned(),
            });
        }
        if self.strategy != "hardware" {
            return Err(PhoneCustodyError::UnsupportedIdentity {
                message: UNKNOWN_PHONE_IDENTITY_MESSAGE.to_owned(),
            });
        }
        if self.keychain_account.trim().is_empty() {
            return Err(PhoneCustodyError::PermanentLoss {
                message: "Saved phone identity record has an empty Keychain account.".to_owned(),
            });
        }
        Fingerprint::from_hex(&self.envelope_checksum).map_err(|_| {
            PhoneCustodyError::PermanentLoss {
                message: "Saved phone identity record has an invalid envelope checksum.".to_owned(),
            }
        })?;
        Fingerprint::from_hex(&self.fingerprint).map_err(|_| PhoneCustodyError::PermanentLoss {
            message: "Saved phone identity record has an invalid fingerprint.".to_owned(),
        })
    }

    pub(crate) fn from_json_bytes(bytes: &[u8]) -> Result<(Self, Fingerprint), PhoneCustodyError> {
        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|err| PhoneCustodyError::PermanentLoss {
                message: format!("Saved phone identity record is corrupt: {err}"),
            })?;
        let obj = value
            .as_object()
            .ok_or_else(|| PhoneCustodyError::PermanentLoss {
                message: "Saved phone identity record must be a JSON object.".to_owned(),
            })?;

        let format = obj
            .get("format")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| PhoneCustodyError::PermanentLoss {
                message: "Saved phone identity record is missing `format`.".to_owned(),
            })?;
        if format != u64::from(FORMAT_V1) {
            return Err(PhoneCustodyError::UnsupportedIdentity {
                message: UNKNOWN_PHONE_IDENTITY_MESSAGE.to_owned(),
            });
        }

        let strategy = obj
            .get("strategy")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| PhoneCustodyError::PermanentLoss {
                message: "Saved phone identity record is missing `strategy`.".to_owned(),
            })?;
        if strategy != "hardware" {
            return Err(PhoneCustodyError::UnsupportedIdentity {
                message: UNKNOWN_PHONE_IDENTITY_MESSAGE.to_owned(),
            });
        }

        let alg = obj
            .get("algorithm")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| PhoneCustodyError::PermanentLoss {
                message: "Saved phone identity record is missing `algorithm`.".to_owned(),
            })?;
        if !matches!(alg, "ml_dsa_87" | "ml_dsa_65") {
            return Err(PhoneCustodyError::UnsupportedIdentity {
                message: UNKNOWN_PHONE_IDENTITY_MESSAGE.to_owned(),
            });
        }

        let record: Self =
            serde_json::from_value(value).map_err(|err| PhoneCustodyError::PermanentLoss {
                message: format!("Saved phone identity record is corrupt: {err}"),
            })?;
        let fingerprint = record.validate()?;
        Ok((record, fingerprint))
    }
}

enum PhoneSignerState {
    Active(IdentitySigner),
    Invalidated(String),
}

struct PhoneSignerSlot {
    identity: CanonicalIdentity,
    state: RwLock<PhoneSignerState>,
}

/// Wraps a loaded phone [`IdentitySigner`] so any permanent hardware signing
/// failure immediately drops the held key handle and latches persistent
/// invalidation for every subsequent caller (`LoadedPhoneIdentity::sign` and
/// `LoadedPhoneIdentity::signer`) without invoking the hardware bridge again,
/// while preserving bounded scheduler context, async submission, and metrics.
struct PhoneWatchedSigner(Arc<PhoneSignerSlot>);

impl PhoneWatchedSigner {
    fn latch_invalidated(slot: &PhoneSignerSlot, reason: String) {
        let previous = {
            let mut guard = slot.state.write().expect("phone signer state lock");
            std::mem::replace(&mut *guard, PhoneSignerState::Invalidated(reason))
        };
        drop(previous);
    }

    fn active_signer(&self) -> Result<IdentitySigner, IdentitySignError> {
        let guard = self.0.state.read().expect("phone signer state lock");
        match &*guard {
            PhoneSignerState::Active(signer) => Ok(signer.clone()),
            PhoneSignerState::Invalidated(reason) => {
                Err(IdentitySignError::permanent(reason.clone()))
            }
        }
    }
}

impl Signer for PhoneWatchedSigner {
    fn identity(&self) -> &CanonicalIdentity {
        &self.0.identity
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, IdentitySignError> {
        let ctx = current_sign_context().unwrap_or_else(SignContext::local);
        self.sign_with_context(message, &ctx)
    }

    fn sign_with_context(
        &self,
        message: &[u8],
        context: &SignContext,
    ) -> Result<Vec<u8>, IdentitySignError> {
        let active = self.active_signer()?;
        match active.sign_with_context(message, context) {
            Ok(signature) => Ok(signature),
            Err(IdentitySignError::Permanent(reason)) => {
                Self::latch_invalidated(&self.0, reason.clone());
                drop(active);
                Err(IdentitySignError::permanent(reason))
            }
            Err(transient @ IdentitySignError::Transient(_)) => Err(transient),
        }
    }

    fn submit_with_context(
        &self,
        message: Vec<u8>,
        context: &SignContext,
    ) -> Result<PendingSignature, IdentitySignError> {
        let active = self.active_signer()?;
        match active.submit_with_context(message, context) {
            Ok(pending) => Ok(pending),
            Err(IdentitySignError::Permanent(reason)) => {
                Self::latch_invalidated(&self.0, reason.clone());
                drop(active);
                Err(IdentitySignError::permanent(reason))
            }
            Err(transient @ IdentitySignError::Transient(_)) => Err(transient),
        }
    }

    fn signing_metrics(&self) -> Option<SignMetricsSnapshot> {
        self.active_signer()
            .ok()
            .and_then(|active| active.signing_metrics())
    }

    fn register_invalidation_listener(&self, listener: InvalidationListener) {
        let guard = self.0.state.read().expect("phone signer state lock");
        match &*guard {
            PhoneSignerState::Active(signer) => {
                let signer = signer.clone();
                drop(guard);
                signer.register_invalidation_listener(listener);
            }
            PhoneSignerState::Invalidated(reason) => {
                let reason = reason.clone();
                drop(guard);
                listener(&reason);
            }
        }
    }
}

/// Active, verified post-quantum phone identity ready to sign.
#[derive(uniffi::Object)]
pub struct LoadedPhoneIdentity {
    record: PhoneIdentityRecord,
    slot: Arc<PhoneSignerSlot>,
    signer: IdentitySigner,
}

impl LoadedPhoneIdentity {
    fn new(record: PhoneIdentityRecord, inner: IdentitySigner) -> Arc<Self> {
        let slot = Arc::new(PhoneSignerSlot {
            identity: inner.identity().clone(),
            state: RwLock::new(PhoneSignerState::Active(inner.clone())),
        });
        let slot_weak = Arc::downgrade(&slot);
        inner.register_invalidation_listener(Arc::new(move |reason| {
            if let Some(slot) = slot_weak.upgrade() {
                PhoneWatchedSigner::latch_invalidated(&slot, reason.to_owned());
            }
        }));
        let signer = IdentitySigner::new(PhoneWatchedSigner(Arc::clone(&slot)));
        Arc::new(Self {
            record,
            slot,
            signer,
        })
    }

    /// Internal accessor for Rust callers in `shaman-thin-client`.
    pub(crate) fn signer(&self) -> &IdentitySigner {
        &self.signer
    }
}

/// Best-effort deleter for the pre-cutover legacy Keychain item, backed by the
/// same [`PhoneBlobStore`] without ever opening or signing with the legacy key.
pub(crate) struct BlobStoreLegacyDeleter(pub(crate) Arc<dyn PhoneBlobStore>);

impl LegacyPhoneKeyDeleter for BlobStoreLegacyDeleter {
    fn delete_legacy_key(&self, account: Option<&str>) -> Result<(), String> {
        let Some(account) = account.filter(|value| !value.is_empty()) else {
            return Ok(());
        };
        self.0
            .delete_blob(account.to_owned())
            .map_err(|err| err.to_string())
    }
}

type LoadedCallback = Arc<dyn Fn() + Send + Sync>;

/// Deferred phone identity provider for [`shaman_pairing::Redeemer`] and
/// [`crate::relays::Relays`].
///
/// Defers Secure Enclave key creation to first use (pairing, relay login, or
/// remote redial) while caching the verified handle once opened or created.
pub(crate) struct LazyPhoneIdentity {
    custody: Arc<PhoneIdentityCustody>,
    loaded: Arc<Mutex<Option<Arc<LoadedPhoneIdentity>>>>,
    on_loaded: Arc<Mutex<Option<LoadedCallback>>>,
}

impl LazyPhoneIdentity {
    pub(crate) fn new(
        custody: Arc<PhoneIdentityCustody>,
        initial: Option<Arc<LoadedPhoneIdentity>>,
    ) -> Self {
        Self {
            custody,
            loaded: Arc::new(Mutex::new(initial)),
            on_loaded: Arc::new(Mutex::new(None)),
        }
    }

    pub(crate) fn set_on_loaded(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        *self
            .on_loaded
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(callback);
    }

    pub(crate) fn custody(&self) -> &Arc<PhoneIdentityCustody> {
        &self.custody
    }

    pub(crate) fn ensure_loaded(&self) -> Result<Arc<LoadedPhoneIdentity>, PhoneCustodyError> {
        if let Some(existing) = self
            .loaded
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .as_ref()
            .filter(|loaded| !loaded.is_invalidated())
            .cloned()
        {
            return Ok(existing);
        }
        let loaded = self.custody.load_or_create()?;
        *self
            .loaded
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(loaded.clone());
        self.notify_loaded();
        Ok(loaded)
    }

    fn notify_loaded(&self) {
        let callback = self
            .on_loaded
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        if let Some(callback) = callback {
            callback();
        }
    }
}

impl Identity for LazyPhoneIdentity {
    fn material(
        &self,
    ) -> futures_util::future::BoxFuture<'_, Result<IdentityMaterial, PairingFailure>> {
        if let Some(existing) = self
            .loaded
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .as_ref()
            .filter(|loaded| !loaded.is_invalidated())
            .cloned()
        {
            let material = IdentityMaterial::new(existing.signer().clone());
            return Box::pin(async move { Ok(material) });
        }
        let custody = self.custody.clone();
        let loaded_slot = self.loaded.clone();
        let on_loaded = self.on_loaded.clone();
        Box::pin(async move {
            let loaded = tokio::task::spawn_blocking(move || custody.load_or_create())
                .await
                .map_err(|err| {
                    PairingFailure::new(
                        SessionErrorCode::IdentityKeyUnavailable,
                        format!("Phone identity task failed: {err}"),
                    )
                })?
                .map_err(|err| {
                    PairingFailure::new(SessionErrorCode::IdentityKeyUnavailable, err.to_string())
                })?;
            let material = IdentityMaterial::new(loaded.signer().clone());
            *loaded_slot
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) = Some(loaded);
            if let Some(callback) = on_loaded
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
            {
                callback();
            }
            Ok(material)
        })
    }

    fn fingerprint(&self) -> anyhow::Result<Option<String>> {
        if let Some(existing) = self
            .loaded
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .as_ref()
        {
            return Ok(Some(existing.fingerprint()));
        }
        match self.custody.read_record() {
            Ok(Some((record, _))) => Ok(Some(record.fingerprint)),
            Ok(None) => Ok(None),
            Err(err) => Err(anyhow::anyhow!("{err}")),
        }
    }
}

#[uniffi::export]
impl LoadedPhoneIdentity {
    pub fn algorithm(&self) -> PhoneKeyAlgorithm {
        self.record.algorithm
    }

    pub fn fingerprint(&self) -> String {
        self.record.fingerprint.clone()
    }

    pub fn storage_summary(&self) -> String {
        format!(
            "In the Secure Enclave ({})",
            self.record.algorithm.display_name()
        )
    }

    pub fn keychain_account(&self) -> String {
        self.record.keychain_account.clone()
    }

    pub fn envelope_checksum(&self) -> String {
        self.record.envelope_checksum.clone()
    }

    pub fn canonical_identity_bytes(&self) -> Vec<u8> {
        self.signer.identity().as_bytes().to_vec()
    }

    /// Returns `true` once a permanent hardware signing failure has invalidated
    /// this loaded identity (preserving stored relationships until explicit recovery).
    pub fn is_invalidated(&self) -> bool {
        matches!(
            *self.slot.state.read().expect("phone signer state lock"),
            PhoneSignerState::Invalidated(_)
        )
    }

    /// Persistent invalidation explanation if [`Self::is_invalidated`] is `true`.
    pub fn invalidation_reason(&self) -> Option<String> {
        match &*self.slot.state.read().expect("phone signer state lock") {
            PhoneSignerState::Active(_) => None,
            PhoneSignerState::Invalidated(reason) => Some(reason.clone()),
        }
    }

    pub fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, PhoneCustodyError> {
        self.signer.sign(&message).map_err(|err| match err {
            IdentitySignError::Permanent(msg) => PhoneCustodyError::PermanentLoss { message: msg },
            IdentitySignError::Transient(msg) => PhoneCustodyError::Blocked { message: msg },
        })
    }

    /// Verifies `signature` over `message` independently via `libcrux-ml-dsa`.
    pub fn verify(&self, message: Vec<u8>, signature: Vec<u8>) -> bool {
        self.signer.identity().verify(&message, &signature).is_ok()
    }
}

struct VerifiedReplacementInner {
    record: PhoneIdentityRecord,
    signer: IdentitySigner,
}

/// A newly created and verified phone replacement identity that has NOT yet
/// modified `phone-identity.json` or cleared existing relationships.
#[derive(uniffi::Object)]
pub struct PreparedPhoneReplacement {
    algorithm: PhoneKeyAlgorithm,
    fingerprint: String,
    keychain_account: String,
    inner: Mutex<Option<VerifiedReplacementInner>>,
}

#[uniffi::export]
impl PreparedPhoneReplacement {
    pub fn algorithm(&self) -> PhoneKeyAlgorithm {
        self.algorithm
    }

    pub fn fingerprint(&self) -> String {
        self.fingerprint.clone()
    }

    pub fn storage_summary(&self) -> String {
        format!("In the Secure Enclave ({})", self.algorithm.display_name())
    }

    pub fn keychain_account(&self) -> String {
        self.keychain_account.clone()
    }
}

/// Structured summary returned when explicit phone recovery commits a verified
/// replacement identity.
#[derive(Clone, uniffi::Record)]
pub struct PhoneRecoverySummary {
    pub loaded: Arc<LoadedPhoneIdentity>,
    pub old_fingerprint: Option<String>,
    pub preserved_device_name: String,
    pub had_relationships: bool,
    pub lingering_authority_warning: String,
}

/// Phone post-quantum identity custody coordinator (ADR-0116, #1134).
#[derive(uniffi::Object)]
pub struct PhoneIdentityCustody {
    directory: PathBuf,
    bridge: Arc<dyn PhoneEnclaveBridge>,
    store: Arc<dyn PhoneBlobStore>,
    op_lock: Mutex<()>,
}

#[uniffi::export]
impl PhoneIdentityCustody {
    #[uniffi::constructor]
    pub fn new(
        directory: String,
        bridge: Arc<dyn PhoneEnclaveBridge>,
        store: Arc<dyn PhoneBlobStore>,
    ) -> Arc<Self> {
        Arc::new(Self {
            directory: PathBuf::from(directory),
            bridge,
            store,
            op_lock: Mutex::default(),
        })
    }

    /// Loads an existing phone identity, or creates the first one automatically
    /// when `phone-identity.json` is absent.
    ///
    /// Never overwrites an existing readable, unreadable, or unsupported record,
    /// and never deletes relationships on failure.
    pub fn load_or_create(&self) -> Result<Arc<LoadedPhoneIdentity>, PhoneCustodyError> {
        let _guard = self.op_lock.lock().expect("phone custody lock");
        self.ensure_no_pending_legacy_migration()?;
        if crate::pq_migration::has_unretired_phone_legacy_key(&self.directory)? {
            return Err(PhoneCustodyError::Persistence {
                message: "An unretired legacy phone identity key is present in thin-client.json; \
                          retire legacy trust before creating a post-quantum phone identity."
                    .to_owned(),
            });
        }
        match self.read_record()? {
            Some((record, expected_fp)) => self.open_and_verify_record(record, expected_fp),
            None => {
                let verified = self.create_and_verify_candidate()?;
                if let Err(err) = self.write_record(&verified.record) {
                    // Marker did not become durable; clean up the new Keychain item best-effort.
                    drop(verified.signer);
                    let _ = self.store.delete_blob(verified.record.keychain_account);
                    return Err(err);
                }
                Ok(LoadedPhoneIdentity::new(verified.record, verified.signer))
            }
        }
    }

    /// Loads an existing phone identity strictly without auto-creating.
    pub fn load_existing(&self) -> Result<Arc<LoadedPhoneIdentity>, PhoneCustodyError> {
        let _guard = self.op_lock.lock().expect("phone custody lock");
        self.ensure_no_pending_legacy_migration()?;
        let Some((record, expected_fp)) = self.read_record()? else {
            return Err(PhoneCustodyError::PermanentLoss {
                message: "No saved phone identity record exists yet.".to_owned(),
            });
        };
        self.open_and_verify_record(record, expected_fp)
    }

    /// Prepares and verifies a brand-new Secure Enclave identity under a fresh
    /// Keychain account without touching `phone-identity.json`, the existing
    /// Keychain item, remotes, relay logins, drafts, or device name.
    pub fn prepare_replacement(&self) -> Result<Arc<PreparedPhoneReplacement>, PhoneCustodyError> {
        let _guard = self.op_lock.lock().expect("phone custody lock");
        let verified = self.create_and_verify_candidate()?;
        Ok(Arc::new(PreparedPhoneReplacement {
            algorithm: verified.record.algorithm,
            fingerprint: verified.record.fingerprint.clone(),
            keychain_account: verified.record.keychain_account.clone(),
            inner: Mutex::new(Some(verified)),
        }))
    }

    /// Commits a verified [`PreparedPhoneReplacement`]: keeps the device name,
    /// clears remotes, relay logins, and drafts, installs the new
    /// `phone-identity.json` atomically, and cleans up the old Keychain item
    /// best-effort.
    pub fn commit_replacement(
        &self,
        prepared: Arc<PreparedPhoneReplacement>,
    ) -> Result<Arc<LoadedPhoneIdentity>, PhoneCustodyError> {
        Ok(self.commit_replacement_with_summary(prepared)?.loaded)
    }

    /// Commits a verified [`PreparedPhoneReplacement`] and returns a
    /// [`PhoneRecoverySummary`] carrying the preserved device name, replaced
    /// fingerprint, whether prior relationships existed, and
    /// [`PHONE_LINGERING_AUTHORITY_WARNING`].
    pub fn commit_replacement_with_summary(
        &self,
        prepared: Arc<PreparedPhoneReplacement>,
    ) -> Result<PhoneRecoverySummary, PhoneCustodyError> {
        self.commit_replacement_inner(prepared, &mut |_| Ok(()))
    }

    /// Discards an uncommitted [`PreparedPhoneReplacement`] and deletes its
    /// Keychain item best-effort without affecting the active identity.
    pub fn discard_replacement(&self, prepared: Arc<PreparedPhoneReplacement>) {
        if let Some(verified) = prepared
            .inner
            .lock()
            .expect("prepared replacement lock")
            .take()
        {
            drop(verified.signer);
            let _ = self.store.delete_blob(verified.record.keychain_account);
        }
    }
}

impl PhoneIdentityCustody {
    fn ensure_no_pending_legacy_migration(&self) -> Result<(), PhoneCustodyError> {
        if crate::pq_migration::has_pending_phone_legacy_migration(&self.directory)? {
            return Err(PhoneCustodyError::Persistence {
                message: "A legacy phone identity migration is still in progress; finish \
                          retiring legacy trust before loading or creating a new identity."
                    .to_owned(),
            });
        }
        Ok(())
    }

    fn commit_replacement_inner(
        &self,
        prepared: Arc<PreparedPhoneReplacement>,
        on_step: &mut dyn FnMut(PhoneRecoveryStep) -> Result<(), PhoneCustodyError>,
    ) -> Result<PhoneRecoverySummary, PhoneCustodyError> {
        let _guard = self.op_lock.lock().expect("phone custody lock");
        self.ensure_no_pending_legacy_migration()?;
        let verified = prepared
            .inner
            .lock()
            .expect("prepared replacement lock")
            .take()
            .ok_or_else(|| PhoneCustodyError::Persistence {
                message: "Prepared replacement was already committed or discarded.".to_owned(),
            })?;

        let (old_fingerprint, old_account) = match self.read_record() {
            Ok(Some((old, _))) => {
                let account = (old.keychain_account != verified.record.keychain_account)
                    .then_some(old.keychain_account);
                (Some(old.fingerprint), account)
            }
            _ => (None, None),
        };

        // Clear local trust (remotes, relays, drafts) while preserving device name
        // BEFORE installing the replacement marker (ADR-0116, Spec #1130).
        let (preserved_device_name, had_relationships) =
            match self.clear_relationships_keeping_name(on_step) {
                Ok(cleared) => cleared,
                Err(err) => {
                    // Put the replacement back so caller can retry or discard it.
                    *prepared.inner.lock().expect("prepared replacement lock") = Some(verified);
                    return Err(err);
                }
            };

        if let Err(err) = on_step(PhoneRecoveryStep::WriteIdentityRecord)
            .and_then(|()| self.write_record(&verified.record))
        {
            *prepared.inner.lock().expect("prepared replacement lock") = Some(verified);
            return Err(err);
        }

        if let Some(old_account) = old_account {
            let _ = self.store.delete_blob(old_account);
        }

        let loaded = LoadedPhoneIdentity::new(verified.record, verified.signer);
        Ok(PhoneRecoverySummary {
            loaded,
            old_fingerprint,
            preserved_device_name,
            had_relationships,
            lingering_authority_warning: PHONE_LINGERING_AUTHORITY_WARNING.to_owned(),
        })
    }

    fn record_path(&self) -> PathBuf {
        self.directory.join(PHONE_IDENTITY_FILE)
    }

    fn read_record(&self) -> Result<Option<(PhoneIdentityRecord, Fingerprint)>, PhoneCustodyError> {
        let path = self.record_path();
        match fs::read(&path) {
            Ok(bytes) => PhoneIdentityRecord::from_json_bytes(&bytes).map(Some),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(PhoneCustodyError::Persistence {
                message: format!("Could not read {}: {err}", path.display()),
            }),
        }
    }

    fn write_record(&self, record: &PhoneIdentityRecord) -> Result<(), PhoneCustodyError> {
        fs::create_dir_all(&self.directory).map_err(|err| PhoneCustodyError::Persistence {
            message: format!(
                "Could not prepare directory {}: {err}",
                self.directory.display()
            ),
        })?;
        shaman_pairing::write_private_json(&self.record_path(), record).map_err(|err| {
            PhoneCustodyError::Persistence {
                message: format!("Could not persist phone identity record: {err:#}"),
            }
        })
    }

    /// Automatic phone algorithm selection: tries Secure Enclave ML-DSA-87 first,
    /// then ML-DSA-65 ONLY on confirmed lack of support for 87. Otherwise stops.
    fn create_and_verify_candidate(&self) -> Result<VerifiedReplacementInner, PhoneCustodyError> {
        if !self.bridge.is_available() {
            return Err(PhoneCustodyError::UnsupportedHardware {
                message: "This phone has no Secure Enclave to keep an identity key in.".to_owned(),
            });
        }

        let (algorithm, created) = self.create_strongest_enclave_key()?;

        let (envelope, envelope_checksum) =
            AppleKeyEnvelope::encode(algorithm.envelope_algorithm(), &created.raw_blob).map_err(
                |err| PhoneCustodyError::PermanentLoss {
                    message: format!("Could not encode Apple key envelope: {err}"),
                },
            )?;

        let keychain_account = fresh_keychain_account()?;
        if let Err(err) = self
            .store
            .write_blob(keychain_account.clone(), envelope.clone())
        {
            return Err(error_from_store(
                "Could not store this phone's new identity key in the Keychain",
                err,
            ));
        }

        // Read back from Keychain to verify exact bytes persisted.
        let read_back = match self.store.read_blob(keychain_account.clone()) {
            Ok(Some(bytes)) if bytes == envelope => bytes,
            Ok(Some(_)) => {
                let _ = self.store.delete_blob(keychain_account);
                return Err(PhoneCustodyError::Blocked {
                    message:
                        "The Keychain returned different identity key bytes than were written."
                            .to_owned(),
                });
            }
            Ok(None) => {
                let _ = self.store.delete_blob(keychain_account);
                return Err(PhoneCustodyError::Blocked {
                    message: "The Keychain did not retain this phone's new identity key."
                        .to_owned(),
                });
            }
            Err(err) => {
                let _ = self.store.delete_blob(keychain_account);
                return Err(error_from_store(
                    "Could not verify this phone's new identity key in the Keychain",
                    err,
                ));
            }
        };

        // Validate the persisted envelope BEFORE selecting the CryptoKit initializer.
        let raw_blob = match AppleKeyEnvelope::decode_and_verify(
            &read_back,
            algorithm.envelope_algorithm(),
            &envelope_checksum,
        ) {
            Ok(blob) => blob,
            Err(err) => {
                let _ = self.store.delete_blob(keychain_account);
                return Err(error_from_envelope(err));
            }
        };

        let key_handle = match self.bridge.open_key(algorithm, raw_blob) {
            Ok(handle) => handle,
            Err(err) => {
                let _ = self.store.delete_blob(keychain_account);
                return Err(error_from_enclave_open(err));
            }
        };

        let opened_pub = key_handle.raw_public_key();
        if opened_pub != created.raw_public_key {
            drop(key_handle);
            let _ = self.store.delete_blob(keychain_account);
            return Err(PhoneCustodyError::PermanentLoss {
                message: "The Secure Enclave reopened a different public key than it created."
                    .to_owned(),
            });
        }

        let signer = match build_signer(algorithm, key_handle) {
            Ok(signer) => signer,
            Err(err) => {
                let _ = self.store.delete_blob(keychain_account);
                return Err(err);
            }
        };

        // Fresh local challenge verification BEFORE persisting or committing!
        let challenge = match fresh_challenge() {
            Ok(bytes) => bytes,
            Err(err) => {
                drop(signer);
                let _ = self.store.delete_blob(keychain_account);
                return Err(err);
            }
        };
        if let Err(err) = signer.self_check(&challenge) {
            drop(signer);
            let _ = self.store.delete_blob(keychain_account);
            return Err(error_from_self_check(err));
        }

        let record = PhoneIdentityRecord {
            format: FORMAT_V1,
            strategy: "hardware".to_owned(),
            algorithm,
            fingerprint: signer.fingerprint().to_hex(),
            keychain_account,
            envelope_checksum,
        };

        Ok(VerifiedReplacementInner { record, signer })
    }

    fn create_strongest_enclave_key(
        &self,
    ) -> Result<(PhoneKeyAlgorithm, PhoneCreatedKey), PhoneCustodyError> {
        if self.bridge.supports_algorithm(PhoneKeyAlgorithm::MlDsa87) {
            match self.bridge.create_key(PhoneKeyAlgorithm::MlDsa87) {
                Ok(created) => return Ok((PhoneKeyAlgorithm::MlDsa87, created)),
                Err(PhoneEnclaveError::AlgorithmUnsupported { .. }) => {}
                Err(PhoneEnclaveError::Unavailable { message }) => {
                    return Err(PhoneCustodyError::UnsupportedHardware { message });
                }
                Err(PhoneEnclaveError::AuthOrLock { message }) => {
                    return Err(PhoneCustodyError::Blocked {
                        message: format!(
                            "Unlock this phone before creating its identity key: {message}"
                        ),
                    });
                }
                Err(PhoneEnclaveError::PermanentChipRefusal { message })
                | Err(PhoneEnclaveError::Other { message }) => {
                    return Err(PhoneCustodyError::Blocked {
                        message: format!(
                            "The Secure Enclave could not create an ML-DSA-87 identity key: \
                             {message}"
                        ),
                    });
                }
            }
        }

        if !self.bridge.supports_algorithm(PhoneKeyAlgorithm::MlDsa65) {
            return Err(PhoneCustodyError::UnsupportedHardware {
                message: "This phone's Secure Enclave does not support ML-DSA-87 or ML-DSA-65; \
                          Shaman on iPhone requires hardware ML-DSA and will not fall back to \
                          software keys."
                    .to_owned(),
            });
        }

        match self.bridge.create_key(PhoneKeyAlgorithm::MlDsa65) {
            Ok(created) => Ok((PhoneKeyAlgorithm::MlDsa65, created)),
            Err(PhoneEnclaveError::AlgorithmUnsupported { .. })
            | Err(PhoneEnclaveError::Unavailable { .. }) => {
                Err(PhoneCustodyError::UnsupportedHardware {
                    message:
                        "This phone's Secure Enclave does not support ML-DSA-87 or ML-DSA-65; \
                              Shaman on iPhone requires hardware ML-DSA and will not fall back to \
                              software keys."
                            .to_owned(),
                })
            }
            Err(PhoneEnclaveError::AuthOrLock { message }) => Err(PhoneCustodyError::Blocked {
                message: format!("Unlock this phone before creating its identity key: {message}"),
            }),
            Err(PhoneEnclaveError::PermanentChipRefusal { message })
            | Err(PhoneEnclaveError::Other { message }) => Err(PhoneCustodyError::Blocked {
                message: format!(
                    "The Secure Enclave could not create an ML-DSA-65 identity key: {message}"
                ),
            }),
        }
    }

    fn open_and_verify_record(
        &self,
        record: PhoneIdentityRecord,
        expected_fingerprint: Fingerprint,
    ) -> Result<Arc<LoadedPhoneIdentity>, PhoneCustodyError> {
        let envelope_bytes = match self.store.read_blob(record.keychain_account.clone()) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                return Err(PhoneCustodyError::PermanentLoss {
                    message: "This phone's identity key is missing from the Keychain.".to_owned(),
                });
            }
            Err(err) => {
                return Err(error_from_store(
                    "This phone's identity key could not be read from the Keychain",
                    err,
                ));
            }
        };

        // CRITICAL GUARD: Validate envelope format, checksum, marker checksum, and algorithm
        // tag BEFORE invoking `bridge.open_key` / any CryptoKit initializer!
        let raw_blob = AppleKeyEnvelope::decode_and_verify(
            &envelope_bytes,
            record.algorithm.envelope_algorithm(),
            &record.envelope_checksum,
        )
        .map_err(error_from_envelope)?;

        if !self.bridge.is_available() {
            return Err(PhoneCustodyError::Blocked {
                message: "This phone's Secure Enclave is not currently available.".to_owned(),
            });
        }
        if !self.bridge.supports_algorithm(record.algorithm) {
            return Err(PhoneCustodyError::Blocked {
                message: format!(
                    "This version of iOS does not support Secure Enclave {} for the saved \
                     identity.",
                    record.algorithm.display_name()
                ),
            });
        }

        let key_handle = self
            .bridge
            .open_key(record.algorithm, raw_blob)
            .map_err(error_from_enclave_open)?;
        let signer = build_signer(record.algorithm, key_handle)?;

        // Check whole 32-byte fingerprint BEFORE signing (catches same-algorithm substitutions).
        if signer.fingerprint() != expected_fingerprint {
            return Err(PhoneCustodyError::PermanentLoss {
                message: format!(
                    "The opened Secure Enclave key fingerprint ({}) does not match this phone's \
                     saved identity record ({expected_fingerprint}).",
                    signer.fingerprint()
                ),
            });
        }

        // Sign and verify a fresh local challenge before accepting the key.
        let challenge = fresh_challenge()?;
        signer
            .self_check(&challenge)
            .map_err(error_from_self_check)?;

        Ok(LoadedPhoneIdentity::new(record, signer))
    }

    fn clear_relationships_keeping_name(
        &self,
        on_step: &mut dyn FnMut(PhoneRecoveryStep) -> Result<(), PhoneCustodyError>,
    ) -> Result<(String, bool), PhoneCustodyError> {
        let records = Records::open(self.directory.clone()).map_err(|err| {
            PhoneCustodyError::Persistence {
                message: format!("Could not open phone records directory: {err:#}"),
            }
        })?;
        // `Records::read()` already returns `Ok(DeviceRecord::default())` when absent;
        // propagate read/parse errors so unreadable `thin-client.json` never silently
        // resets the device name.
        let existing_record = records
            .read()
            .map_err(|err| PhoneCustodyError::Persistence {
                message: format!("Could not read saved device record: {err:#}"),
            })?;

        let entries =
            fs::read_dir(&self.directory).map_err(|err| PhoneCustodyError::Persistence {
                message: format!("Could not list {}: {err}", self.directory.display()),
            })?;
        let mut to_remove = Vec::new();
        let mut had_relationships = false;
        for entry in entries {
            let entry = entry.map_err(|err| PhoneCustodyError::Persistence {
                message: format!("Could not read directory entry: {err}"),
            })?;
            let name = entry.file_name();
            if name == RECORD_FILE || name == PHONE_IDENTITY_FILE {
                continue;
            }
            let path = entry.path();
            if held_relationship(&path) {
                had_relationships = true;
            }
            to_remove.push(path);
        }

        on_step(PhoneRecoveryStep::UpdateDeviceRecord)?;
        let preserved_name = existing_record.name.clone();
        let had_relationships = existing_record.pair_again || had_relationships;
        let updated = DeviceRecord {
            pair_again: had_relationships,
            ..DeviceRecord::named(existing_record.name)
        };
        records
            .write(&updated)
            .map_err(|err| PhoneCustodyError::Persistence {
                message: format!("Could not update device record: {err:#}"),
            })?;

        on_step(PhoneRecoveryStep::RemoveRemoteFiles)?;
        for path in to_remove {
            let removed = if path.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            removed.map_err(|err| PhoneCustodyError::Persistence {
                message: format!("Could not remove {}: {err}", path.display()),
            })?;
        }
        Ok((preserved_name, had_relationships))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PhoneRecoveryStep {
    UpdateDeviceRecord,
    RemoveRemoteFiles,
    WriteIdentityRecord,
}

fn held_relationship(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name != shaman_pairing::REMOTES_FILE && name != RELAYS_FILE {
        return false;
    }
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<serde_json::Value>>(&bytes).ok())
        .is_none_or(|entries| !entries.is_empty())
}

struct PhoneEnclaveSigningJob {
    identity: CanonicalIdentity,
    key_handle: Arc<dyn PhoneEnclaveKey>,
}

impl HardwareSigningJob for PhoneEnclaveSigningJob {
    fn sign_attempt(
        &mut self,
        message: &[u8],
        guard: &AttemptGuard,
    ) -> Result<Vec<u8>, JobFailure> {
        guard.check()?;
        let signature = self
            .key_handle
            .sign(message.to_vec())
            .map_err(|err| match err {
                PhoneEnclaveError::PermanentChipRefusal { message } => {
                    JobFailure::Permanent(message)
                }
                PhoneEnclaveError::Unavailable { message }
                | PhoneEnclaveError::AlgorithmUnsupported { message }
                | PhoneEnclaveError::AuthOrLock { message }
                | PhoneEnclaveError::Other { message } => JobFailure::Transient(message),
            })?;
        let (min_len, max_len) = self.identity.algorithm().signature_len_bounds();
        if signature.len() < min_len || signature.len() > max_len {
            return Err(JobFailure::Permanent(format!(
                "phone Secure Enclave returned {} signature bytes, expected {}..={}",
                signature.len(),
                min_len,
                max_len
            )));
        }
        Ok(signature)
    }

    fn reopen(&mut self) -> Result<(), JobFailure> {
        Ok(())
    }
}

fn build_signer(
    algorithm: PhoneKeyAlgorithm,
    key_handle: Arc<dyn PhoneEnclaveKey>,
) -> Result<IdentitySigner, PhoneCustodyError> {
    let raw_pub = key_handle.raw_public_key();
    let identity = algorithm
        .canonical_identity(&raw_pub)
        .map_err(|message| PhoneCustodyError::PermanentLoss { message })?;
    let job = PhoneEnclaveSigningJob {
        identity: identity.clone(),
        key_handle,
    };
    let scheduled = ScheduledSigner::try_spawn_hardware(
        move || Ok((identity, job)),
        SigningSchedulerConfig::default(),
        |err| PhoneCustodyError::Blocked {
            message: format!("Could not start phone signing thread: {err}"),
        },
    )?;
    Ok(IdentitySigner::new(scheduled))
}

fn fresh_challenge() -> Result<Vec<u8>, PhoneCustodyError> {
    let nonce = generate_ml_dsa_seed().map_err(|err| PhoneCustodyError::Blocked {
        message: format!("OS random source failed while generating challenge: {err}"),
    })?;
    let mut challenge = Vec::with_capacity(LOCAL_CHALLENGE_PREFIX.len() + nonce.len());
    challenge.extend_from_slice(LOCAL_CHALLENGE_PREFIX);
    challenge.extend_from_slice(nonce.as_slice());
    Ok(challenge)
}

fn fresh_keychain_account() -> Result<String, PhoneCustodyError> {
    let bytes = generate_ml_dsa_seed().map_err(|err| PhoneCustodyError::Blocked {
        message: format!("OS random source failed while naming Keychain item: {err}"),
    })?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::from("pq-identity-");
    for &b in &bytes[..16] {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok(out)
}

fn error_from_store(prefix: &str, err: PhoneStoreError) -> PhoneCustodyError {
    match err {
        PhoneStoreError::Locked { message } => PhoneCustodyError::Blocked {
            message: format!("{prefix} (Keychain locked): {message}"),
        },
        PhoneStoreError::Failed { message } => PhoneCustodyError::Blocked {
            message: format!("{prefix}: {message}"),
        },
    }
}

fn error_from_envelope(err: AppleEnvelopeError) -> PhoneCustodyError {
    PhoneCustodyError::PermanentLoss {
        message: format!("This phone's stored identity key envelope is invalid: {err}"),
    }
}

fn error_from_enclave_open(err: PhoneEnclaveError) -> PhoneCustodyError {
    match err {
        PhoneEnclaveError::PermanentChipRefusal { message } => PhoneCustodyError::PermanentLoss {
            message: format!("The Secure Enclave permanently refused this phone's key: {message}"),
        },
        PhoneEnclaveError::AuthOrLock { message } => PhoneCustodyError::Blocked {
            message: format!("Unlock this phone to use its identity key: {message}"),
        },
        PhoneEnclaveError::Unavailable { message }
        | PhoneEnclaveError::AlgorithmUnsupported { message }
        | PhoneEnclaveError::Other { message } => PhoneCustodyError::Blocked { message },
    }
}

fn error_from_self_check(err: SelfCheckError) -> PhoneCustodyError {
    match err {
        SelfCheckError::Sign(IdentitySignError::Transient(message)) => {
            PhoneCustodyError::Blocked { message }
        }
        SelfCheckError::Sign(IdentitySignError::Permanent(message)) => {
            PhoneCustodyError::PermanentLoss { message }
        }
        SelfCheckError::Verify(verify_err) => PhoneCustodyError::PermanentLoss {
            message: format!(
                "This phone's identity key failed its local signature check: {verify_err}"
            ),
        },
    }
}

#[cfg(test)]
pub(crate) mod test_enclave {
    use std::{
        collections::HashMap,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use shaman_identity::{
        ML_DSA_SEED_LEN, SoftwareMlDsa65Signer, SoftwareMlDsa87Signer, generate_ml_dsa_seed,
    };

    use super::*;

    /// In-memory Keychain blob store for unit tests.
    #[derive(Default)]
    pub(crate) struct MemoryPhoneBlobStore {
        items: Mutex<HashMap<String, Vec<u8>>>,
        pub(crate) deleted_accounts: Mutex<Vec<String>>,
    }

    impl MemoryPhoneBlobStore {
        pub(crate) fn insert_raw(&self, account: &str, bytes: Vec<u8>) {
            self.items.lock().unwrap().insert(account.to_owned(), bytes);
        }

        pub(crate) fn contains(&self, account: &str) -> bool {
            self.items.lock().unwrap().contains_key(account)
        }
    }

    impl PhoneBlobStore for MemoryPhoneBlobStore {
        fn read_blob(&self, item_account: String) -> Result<Option<Vec<u8>>, PhoneStoreError> {
            Ok(self.items.lock().unwrap().get(&item_account).cloned())
        }

        fn write_blob(
            &self,
            item_account: String,
            envelope_bytes: Vec<u8>,
        ) -> Result<(), PhoneStoreError> {
            self.items
                .lock()
                .unwrap()
                .insert(item_account, envelope_bytes);
            Ok(())
        }

        fn delete_blob(&self, item_account: String) -> Result<(), PhoneStoreError> {
            self.deleted_accounts
                .lock()
                .unwrap()
                .push(item_account.clone());
            self.items.lock().unwrap().remove(&item_account);
            Ok(())
        }
    }

    enum SoftwareKeyMaterial {
        MlDsa87(Box<SoftwareMlDsa87Signer>),
        MlDsa65(Box<SoftwareMlDsa65Signer>),
    }

    struct SoftwareEnclaveKey {
        material: SoftwareKeyMaterial,
        sign_calls: Arc<AtomicUsize>,
        refuse_sign: Arc<Mutex<Option<PhoneEnclaveError>>>,
    }

    impl PhoneEnclaveKey for SoftwareEnclaveKey {
        fn raw_public_key(&self) -> Vec<u8> {
            match &self.material {
                SoftwareKeyMaterial::MlDsa87(signer) => signer.public_key_bytes().to_vec(),
                SoftwareKeyMaterial::MlDsa65(signer) => signer.public_key_bytes().to_vec(),
            }
        }

        fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, PhoneEnclaveError> {
            self.sign_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self.refuse_sign.lock().unwrap().clone() {
                return Err(err);
            }
            let result = match &self.material {
                SoftwareKeyMaterial::MlDsa87(signer) => {
                    signer.sign_pure(&message).map(|sig| sig.to_vec())
                }
                SoftwareKeyMaterial::MlDsa65(signer) => {
                    signer.sign_pure(&message).map(|sig| sig.to_vec())
                }
            };
            result.map_err(|err| PhoneEnclaveError::Other {
                message: err.to_string(),
            })
        }
    }

    /// Cross-platform software Secure Enclave test double.
    #[derive(Default)]
    pub(crate) struct SoftwarePhoneEnclave {
        pub(crate) create_calls: AtomicUsize,
        pub(crate) open_calls: AtomicUsize,
        pub(crate) sign_calls: Arc<AtomicUsize>,
        pub(crate) fail_open: Mutex<Option<PhoneEnclaveError>>,
        pub(crate) fail_sign: Arc<Mutex<Option<PhoneEnclaveError>>>,
    }

    impl PhoneEnclaveBridge for SoftwarePhoneEnclave {
        fn is_available(&self) -> bool {
            true
        }

        fn supports_algorithm(&self, _algorithm: PhoneKeyAlgorithm) -> bool {
            true
        }

        fn create_key(
            &self,
            algorithm: PhoneKeyAlgorithm,
        ) -> Result<PhoneCreatedKey, PhoneEnclaveError> {
            self.create_calls.fetch_add(1, Ordering::SeqCst);
            let seed = generate_ml_dsa_seed().map_err(|err| PhoneEnclaveError::Other {
                message: err.to_string(),
            })?;
            let raw_public_key = match algorithm {
                PhoneKeyAlgorithm::MlDsa87 => SoftwareMlDsa87Signer::from_seed(&seed)
                    .public_key_bytes()
                    .to_vec(),
                PhoneKeyAlgorithm::MlDsa65 => SoftwareMlDsa65Signer::from_seed(&seed)
                    .public_key_bytes()
                    .to_vec(),
            };
            Ok(PhoneCreatedKey {
                raw_blob: seed.to_vec(),
                raw_public_key,
            })
        }

        fn open_key(
            &self,
            algorithm: PhoneKeyAlgorithm,
            raw_blob: Vec<u8>,
        ) -> Result<Arc<dyn PhoneEnclaveKey>, PhoneEnclaveError> {
            self.open_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(err) = self.fail_open.lock().unwrap().clone() {
                return Err(err);
            }
            let seed: [u8; ML_DSA_SEED_LEN] =
                raw_blob
                    .try_into()
                    .map_err(|_| PhoneEnclaveError::PermanentChipRefusal {
                        message: "corrupted Secure Enclave key blob".to_owned(),
                    })?;
            let material = match algorithm {
                PhoneKeyAlgorithm::MlDsa87 => {
                    SoftwareKeyMaterial::MlDsa87(Box::new(SoftwareMlDsa87Signer::from_seed(&seed)))
                }
                PhoneKeyAlgorithm::MlDsa65 => {
                    SoftwareKeyMaterial::MlDsa65(Box::new(SoftwareMlDsa65Signer::from_seed(&seed)))
                }
            };
            Ok(Arc::new(SoftwareEnclaveKey {
                material,
                sign_calls: self.sign_calls.clone(),
                refuse_sign: self.fail_sign.clone(),
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    use shaman_identity::{ML_DSA_SEED_LEN, SoftwareMlDsa65Signer, SoftwareMlDsa87Signer};

    use super::*;

    #[derive(Default)]
    struct MemoryPhoneStore {
        items: Mutex<HashMap<String, Vec<u8>>>,
        locked: AtomicBool,
        fail_write: AtomicBool,
    }

    impl PhoneBlobStore for MemoryPhoneStore {
        fn read_blob(&self, item_account: String) -> Result<Option<Vec<u8>>, PhoneStoreError> {
            if self.locked.load(Ordering::SeqCst) {
                return Err(PhoneStoreError::Locked {
                    message: "errSecInteractionNotAllowed".to_owned(),
                });
            }
            Ok(self.items.lock().unwrap().get(&item_account).cloned())
        }

        fn write_blob(
            &self,
            item_account: String,
            envelope_bytes: Vec<u8>,
        ) -> Result<(), PhoneStoreError> {
            if self.locked.load(Ordering::SeqCst) {
                return Err(PhoneStoreError::Locked {
                    message: "errSecInteractionNotAllowed".to_owned(),
                });
            }
            if self.fail_write.load(Ordering::SeqCst) {
                return Err(PhoneStoreError::Failed {
                    message: "injected Keychain write error".to_owned(),
                });
            }
            self.items
                .lock()
                .unwrap()
                .insert(item_account, envelope_bytes);
            Ok(())
        }

        fn delete_blob(&self, item_account: String) -> Result<(), PhoneStoreError> {
            if self.locked.load(Ordering::SeqCst) {
                return Err(PhoneStoreError::Locked {
                    message: "errSecInteractionNotAllowed".to_owned(),
                });
            }
            self.items.lock().unwrap().remove(&item_account);
            Ok(())
        }
    }

    type PhoneSignGate = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

    #[derive(Default)]
    struct SharedSignSpy {
        fail_sign: Mutex<Option<PhoneEnclaveError>>,
        gate: Mutex<Option<PhoneSignGate>>,
        corrupt_sig: AtomicBool,
        sign_calls: AtomicUsize,
        live_keys: AtomicUsize,
    }

    struct SpyPhoneBridge {
        available: AtomicBool,
        supports_87: AtomicBool,
        supports_65: AtomicBool,
        fail_create_87: Mutex<Option<PhoneEnclaveError>>,
        fail_create_65: Mutex<Option<PhoneEnclaveError>>,
        fail_open: Mutex<Option<PhoneEnclaveError>>,
        sign_spy: Arc<SharedSignSpy>,
        open_calls: Mutex<Vec<(PhoneKeyAlgorithm, Vec<u8>)>>,
    }

    impl Default for SpyPhoneBridge {
        fn default() -> Self {
            Self {
                available: AtomicBool::new(true),
                supports_87: AtomicBool::new(true),
                supports_65: AtomicBool::new(true),
                fail_create_87: Mutex::default(),
                fail_create_65: Mutex::default(),
                fail_open: Mutex::default(),
                sign_spy: Arc::default(),
                open_calls: Mutex::default(),
            }
        }
    }

    impl SpyPhoneBridge {
        fn open_count(&self) -> usize {
            self.open_calls.lock().unwrap().len()
        }

        fn sign_count(&self) -> usize {
            self.sign_spy.sign_calls.load(Ordering::SeqCst)
        }

        fn live_key_count(&self) -> usize {
            self.sign_spy.live_keys.load(Ordering::SeqCst)
        }

        fn clear_spy(&self) {
            self.open_calls.lock().unwrap().clear();
            self.sign_spy.sign_calls.store(0, Ordering::SeqCst);
        }
    }

    enum FakePhoneMaterial {
        MlDsa87(Box<SoftwareMlDsa87Signer>),
        MlDsa65(Box<SoftwareMlDsa65Signer>),
    }

    struct SpyPhoneKey {
        material: FakePhoneMaterial,
        sign_spy: Arc<SharedSignSpy>,
    }

    impl Drop for SpyPhoneKey {
        fn drop(&mut self) {
            self.sign_spy.live_keys.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl PhoneEnclaveKey for SpyPhoneKey {
        fn raw_public_key(&self) -> Vec<u8> {
            match &self.material {
                FakePhoneMaterial::MlDsa87(s) => s.public_key_bytes().to_vec(),
                FakePhoneMaterial::MlDsa65(s) => s.public_key_bytes().to_vec(),
            }
        }

        fn sign(&self, message: Vec<u8>) -> Result<Vec<u8>, PhoneEnclaveError> {
            self.sign_spy.sign_calls.fetch_add(1, Ordering::SeqCst);
            if let Some((entered, release)) = self.sign_spy.gate.lock().unwrap().take() {
                let _ = entered.send(());
                let _ = release.recv();
            }
            if let Some(err) = self.sign_spy.fail_sign.lock().unwrap().clone() {
                return Err(err);
            }
            let mut sig = match &self.material {
                FakePhoneMaterial::MlDsa87(s) => s.sign_pure(&message).unwrap().to_vec(),
                FakePhoneMaterial::MlDsa65(s) => s.sign_pure(&message).unwrap().to_vec(),
            };
            if self.sign_spy.corrupt_sig.load(Ordering::SeqCst) {
                sig[0] ^= 0xff;
            }
            Ok(sig)
        }
    }

    impl PhoneEnclaveBridge for SpyPhoneBridge {
        fn is_available(&self) -> bool {
            self.available.load(Ordering::SeqCst)
        }

        fn supports_algorithm(&self, algorithm: PhoneKeyAlgorithm) -> bool {
            if !self.is_available() {
                return false;
            }
            match algorithm {
                PhoneKeyAlgorithm::MlDsa87 => self.supports_87.load(Ordering::SeqCst),
                PhoneKeyAlgorithm::MlDsa65 => self.supports_65.load(Ordering::SeqCst),
            }
        }

        fn create_key(
            &self,
            algorithm: PhoneKeyAlgorithm,
        ) -> Result<PhoneCreatedKey, PhoneEnclaveError> {
            if !self.is_available() {
                return Err(PhoneEnclaveError::Unavailable {
                    message: "no Secure Enclave".to_owned(),
                });
            }
            match algorithm {
                PhoneKeyAlgorithm::MlDsa87 => {
                    if let Some(err) = self.fail_create_87.lock().unwrap().clone() {
                        return Err(err);
                    }
                    let (signer, seed) = SoftwareMlDsa87Signer::generate().unwrap();
                    let mut blob = vec![0x87];
                    blob.extend_from_slice(seed.as_slice());
                    Ok(PhoneCreatedKey {
                        raw_blob: blob,
                        raw_public_key: signer.public_key_bytes().to_vec(),
                    })
                }
                PhoneKeyAlgorithm::MlDsa65 => {
                    if let Some(err) = self.fail_create_65.lock().unwrap().clone() {
                        return Err(err);
                    }
                    let (signer, seed) = SoftwareMlDsa65Signer::generate().unwrap();
                    let mut blob = vec![0x65];
                    blob.extend_from_slice(seed.as_slice());
                    Ok(PhoneCreatedKey {
                        raw_blob: blob,
                        raw_public_key: signer.public_key_bytes().to_vec(),
                    })
                }
            }
        }

        fn open_key(
            &self,
            algorithm: PhoneKeyAlgorithm,
            raw_blob: Vec<u8>,
        ) -> Result<Arc<dyn PhoneEnclaveKey>, PhoneEnclaveError> {
            self.open_calls
                .lock()
                .unwrap()
                .push((algorithm, raw_blob.clone()));
            if let Some(err) = self.fail_open.lock().unwrap().clone() {
                return Err(err);
            }
            let (&tag, seed_bytes) =
                raw_blob
                    .split_first()
                    .ok_or_else(|| PhoneEnclaveError::PermanentChipRefusal {
                        message: "empty blob".to_owned(),
                    })?;
            let expected_tag = match algorithm {
                PhoneKeyAlgorithm::MlDsa87 => 0x87,
                PhoneKeyAlgorithm::MlDsa65 => 0x65,
            };
            assert_eq!(
                tag, expected_tag,
                "BUG: wrong-algorithm blob reached CryptoKit open_key!"
            );
            let seed: [u8; ML_DSA_SEED_LEN] =
                seed_bytes
                    .try_into()
                    .map_err(|_| PhoneEnclaveError::PermanentChipRefusal {
                        message: "bad seed len".to_owned(),
                    })?;
            let material = match algorithm {
                PhoneKeyAlgorithm::MlDsa87 => {
                    FakePhoneMaterial::MlDsa87(Box::new(SoftwareMlDsa87Signer::from_seed(&seed)))
                }
                PhoneKeyAlgorithm::MlDsa65 => {
                    FakePhoneMaterial::MlDsa65(Box::new(SoftwareMlDsa65Signer::from_seed(&seed)))
                }
            };
            self.sign_spy.live_keys.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(SpyPhoneKey {
                material,
                sign_spy: Arc::clone(&self.sign_spy),
            }))
        }
    }

    #[test]
    fn phone_automatically_selects_87_then_65_only_on_confirmed_unsupported_never_software() {
        // 1. Both supported -> picks ML-DSA-87.
        let dir = tempfile::tempdir().unwrap();
        let bridge = Arc::new(SpyPhoneBridge::default());
        let store = Arc::new(MemoryPhoneStore::default());
        let custody = PhoneIdentityCustody::new(
            dir.path().to_string_lossy().into_owned(),
            bridge.clone(),
            store.clone(),
        );
        let loaded = custody.load_or_create().unwrap();
        assert_eq!(loaded.algorithm(), PhoneKeyAlgorithm::MlDsa87);
        assert_eq!(
            loaded.storage_summary(),
            "In the Secure Enclave (ML-DSA-87)"
        );
        let sig = loaded.sign(b"hello-phone".to_vec()).unwrap();
        assert!(loaded.verify(b"hello-phone".to_vec(), sig));

        // 2. 87 confirmed unsupported -> automatically descends to ML-DSA-65.
        let dir65 = tempfile::tempdir().unwrap();
        let bridge65 = Arc::new(SpyPhoneBridge::default());
        bridge65.supports_87.store(false, Ordering::SeqCst);
        let store65 = Arc::new(MemoryPhoneStore::default());
        let custody65 = PhoneIdentityCustody::new(
            dir65.path().to_string_lossy().into_owned(),
            bridge65,
            store65,
        );
        let loaded65 = custody65.load_or_create().unwrap();
        assert_eq!(loaded65.algorithm(), PhoneKeyAlgorithm::MlDsa65);
        assert_eq!(
            loaded65.storage_summary(),
            "In the Secure Enclave (ML-DSA-65)"
        );
        let sig65 = loaded65.sign(b"hello-65".to_vec()).unwrap();
        assert!(loaded65.verify(b"hello-65".to_vec(), sig65));

        // 3. 87 locked (AuthOrLock) -> MUST NOT descend to 65!
        let dir_lock = tempfile::tempdir().unwrap();
        let bridge_lock = Arc::new(SpyPhoneBridge::default());
        *bridge_lock.fail_create_87.lock().unwrap() = Some(PhoneEnclaveError::AuthOrLock {
            message: "locked".to_owned(),
        });
        let store_lock = Arc::new(MemoryPhoneStore::default());
        let custody_lock = PhoneIdentityCustody::new(
            dir_lock.path().to_string_lossy().into_owned(),
            bridge_lock,
            store_lock.clone(),
        );
        let err = custody_lock.load_or_create().err().unwrap();
        assert!(matches!(err, PhoneCustodyError::Blocked { .. }), "{err:?}");
        assert!(store_lock.items.lock().unwrap().is_empty());
        assert!(!dir_lock.path().join(PHONE_IDENTITY_FILE).exists());

        // 4. Neither 87 nor 65 supported -> stops with UnsupportedHardware, never software!
        let dir_none = tempfile::tempdir().unwrap();
        let bridge_none = Arc::new(SpyPhoneBridge::default());
        bridge_none.supports_87.store(false, Ordering::SeqCst);
        bridge_none.supports_65.store(false, Ordering::SeqCst);
        let store_none = Arc::new(MemoryPhoneStore::default());
        let custody_none = PhoneIdentityCustody::new(
            dir_none.path().to_string_lossy().into_owned(),
            bridge_none,
            store_none.clone(),
        );
        let err = custody_none.load_or_create().err().unwrap();
        assert!(
            matches!(err, PhoneCustodyError::UnsupportedHardware { .. }),
            "{err:?}"
        );
        assert!(store_none.items.lock().unwrap().is_empty());
        assert!(!dir_none.path().join(PHONE_IDENTITY_FILE).exists());
    }

    #[test]
    fn phone_bridge_spy_rejects_damaged_and_swapped_envelopes_before_cryptokit() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = Arc::new(SpyPhoneBridge::default());
        let store = Arc::new(MemoryPhoneStore::default());
        let custody = PhoneIdentityCustody::new(
            dir.path().to_string_lossy().into_owned(),
            bridge.clone(),
            store.clone(),
        );
        let loaded = custody.load_or_create().unwrap();
        let account = loaded.keychain_account();
        let orig_envelope = store.read_blob(account.clone()).unwrap().unwrap();
        let record_path = dir.path().join(PHONE_IDENTITY_FILE);
        let orig_record_bytes = fs::read(&record_path).unwrap();

        let other_65 = bridge.create_key(PhoneKeyAlgorithm::MlDsa65).unwrap();
        let (env_65, cs_65) =
            AppleKeyEnvelope::encode(AppleEnvelopeAlgorithm::MlDsa65, &other_65.raw_blob).unwrap();

        let cases: Vec<(&str, Vec<u8>, Option<String>)> = vec![
            (
                "damaged magic",
                {
                    let mut b = orig_envelope.clone();
                    b[0] ^= 0xff;
                    b
                },
                None,
            ),
            (
                "bad format",
                {
                    let mut b = orig_envelope.clone();
                    b[4] = 0x09;
                    b
                },
                None,
            ),
            (
                "corrupt blob checksum",
                {
                    let mut b = orig_envelope.clone();
                    b[13] ^= 0x01;
                    b
                },
                None,
            ),
            (
                "truncated",
                orig_envelope[..orig_envelope.len() - 2].to_vec(),
                None,
            ),
            ("raw wrong blob", other_65.raw_blob.clone(), None),
            ("swapped 65 envelope (wrong checksum)", env_65.clone(), None),
            (
                "swapped 65 envelope (matching checksum, wrong alg tag)",
                env_65,
                Some(cs_65),
            ),
        ];

        for (name, bytes, override_cs) in cases {
            if let Some(cs) = override_cs {
                let mut rec: PhoneIdentityRecord =
                    serde_json::from_slice(&orig_record_bytes).unwrap();
                rec.envelope_checksum = cs;
                shaman_pairing::write_private_json(&record_path, &rec).unwrap();
            } else {
                fs::write(&record_path, &orig_record_bytes).unwrap();
            }
            store.write_blob(account.clone(), bytes).unwrap();
            bridge.clear_spy();
            let err = custody.load_existing().err().unwrap_or_else(|| {
                panic!("case {name:?} must fail");
            });
            assert_eq!(
                bridge.open_count(),
                0,
                "case {name:?} called CryptoKit open_key!"
            );
            assert!(
                matches!(err, PhoneCustodyError::PermanentLoss { .. }),
                "{name}: {err:?}"
            );
        }
    }

    #[test]
    fn phone_same_algorithm_substitution_caught_by_pin_and_challenge() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = Arc::new(SpyPhoneBridge::default());
        let store = Arc::new(MemoryPhoneStore::default());
        let custody = PhoneIdentityCustody::new(
            dir.path().to_string_lossy().into_owned(),
            bridge.clone(),
            store.clone(),
        );
        let loaded = custody.load_or_create().unwrap();
        let account = loaded.keychain_account();
        let orig_envelope = store.read_blob(account.clone()).unwrap().unwrap();
        let record_path = dir.path().join(PHONE_IDENTITY_FILE);
        let orig_record: PhoneIdentityRecord =
            serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();

        // 1. Different ML-DSA-87 key with updated envelope checksum -> caught by whole 32-byte pin!
        let sub_87 = bridge.create_key(PhoneKeyAlgorithm::MlDsa87).unwrap();
        let (sub_env, sub_cs) =
            AppleKeyEnvelope::encode(AppleEnvelopeAlgorithm::MlDsa87, &sub_87.raw_blob).unwrap();
        store.write_blob(account.clone(), sub_env).unwrap();
        let mut updated_rec = orig_record.clone();
        updated_rec.envelope_checksum = sub_cs;
        shaman_pairing::write_private_json(&record_path, &updated_rec).unwrap();

        let err = custody.load_existing().err().unwrap();
        assert!(
            matches!(err, PhoneCustodyError::PermanentLoss { ref message } if message.contains("fingerprint")),
            "expected fingerprint mismatch, got {err:?}"
        );

        // 2. Restore original key + corrupt signature -> caught by fresh local challenge!
        store.write_blob(account, orig_envelope).unwrap();
        shaman_pairing::write_private_json(&record_path, &orig_record).unwrap();
        bridge.sign_spy.corrupt_sig.store(true, Ordering::SeqCst);
        let err = custody.load_existing().err().unwrap();
        assert!(
            matches!(err, PhoneCustodyError::PermanentLoss { ref message } if message.contains("signature check")),
            "expected challenge failure, got {err:?}"
        );
    }

    #[test]
    fn phone_refusal_and_replacement_preserve_data_until_verified_commit() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = Arc::new(SpyPhoneBridge::default());
        let store = Arc::new(MemoryPhoneStore::default());
        let custody = PhoneIdentityCustody::new(
            dir.path().to_string_lossy().into_owned(),
            bridge.clone(),
            store.clone(),
        );

        // Set up initial identity plus device name, remotes, relays, and drafts.
        let initial = custody.load_or_create().unwrap();
        let records = Records::open(dir.path().to_path_buf()).unwrap();
        records
            .write(&DeviceRecord::named("Jake's iPhone".to_owned()))
            .unwrap();
        let remotes_path = dir.path().join(shaman_pairing::REMOTES_FILE);
        let relays_path = dir.path().join(RELAYS_FILE);
        let drafts_path = dir.path().join("drafts.json");
        fs::write(&remotes_path, br#"[{"name":"workstation"}]"#).unwrap();
        fs::write(&relays_path, br#"[{"address":"https://relay.example"}]"#).unwrap();
        fs::write(&drafts_path, br#"{"workstation/1":"unsent"}"#).unwrap();

        // 1. Keychain lock or permanent chip refusal on load NEVER deletes remotes, relays, drafts, or name.
        store.locked.store(true, Ordering::SeqCst);
        assert!(matches!(
            custody.load_or_create(),
            Err(PhoneCustodyError::Blocked { .. })
        ));
        store.locked.store(false, Ordering::SeqCst);

        *bridge.fail_open.lock().unwrap() = Some(PhoneEnclaveError::PermanentChipRefusal {
            message: "CryptoTokenKit -3".to_owned(),
        });
        assert!(matches!(
            custody.load_or_create(),
            Err(PhoneCustodyError::PermanentLoss { .. })
        ));
        assert!(remotes_path.exists());
        assert!(relays_path.exists());
        assert!(drafts_path.exists());
        assert_eq!(records.read().unwrap().name, "Jake's iPhone");
        *bridge.fail_open.lock().unwrap() = None;

        // 2. Failed replacement preparation leaves everything intact and cleans up its orphan Keychain item.
        bridge.sign_spy.corrupt_sig.store(true, Ordering::SeqCst);
        assert!(matches!(
            custody.prepare_replacement(),
            Err(PhoneCustodyError::PermanentLoss { .. })
        ));
        assert_eq!(store.items.lock().unwrap().len(), 1, "no orphan left");
        assert!(remotes_path.exists());
        assert!(drafts_path.exists());
        bridge.sign_spy.corrupt_sig.store(false, Ordering::SeqCst);

        // 3. Successful replacement preparation does NOT clear relationships yet!
        let prepared = custody.prepare_replacement().unwrap();
        assert_ne!(prepared.fingerprint(), initial.fingerprint());
        assert!(remotes_path.exists(), "preserved until commit");
        assert!(relays_path.exists(), "preserved until commit");
        assert!(drafts_path.exists(), "preserved until commit");

        // 4. Commit replacement: keeps device name, marks pair_again, clears remotes/relays/drafts,
        // installs new phone-identity.json, and deletes the old Keychain item!
        let committed = custody.commit_replacement(prepared).unwrap();
        assert_ne!(committed.fingerprint(), initial.fingerprint());
        let after_record = records.read().unwrap();
        assert_eq!(after_record.name, "Jake's iPhone");
        assert!(after_record.pair_again);
        assert!(!remotes_path.exists());
        assert!(!relays_path.exists());
        assert!(!drafts_path.exists());
        assert_eq!(store.items.lock().unwrap().len(), 1, "old key cleaned up");
        assert!(
            store
                .read_blob(initial.keychain_account())
                .unwrap()
                .is_none()
        );

        // 5. Reload after simulated restart finds the committed replacement.
        let reloaded = custody.load_existing().unwrap();
        assert_eq!(reloaded.fingerprint(), committed.fingerprint());
    }

    #[test]
    fn phone_permanent_signing_failure_invalidates_identity_immediately_without_reinvoking_bridge()
    {
        let dir = tempfile::tempdir().unwrap();
        let bridge = Arc::new(SpyPhoneBridge::default());
        let store = Arc::new(MemoryPhoneStore::default());
        let custody = PhoneIdentityCustody::new(
            dir.path().to_string_lossy().into_owned(),
            bridge.clone(),
            store.clone(),
        );

        let loaded = custody.load_or_create().unwrap();
        assert!(!loaded.is_invalidated());
        assert!(loaded.invalidation_reason().is_none());
        assert_eq!(bridge.live_key_count(), 1);

        let remotes_path = dir.path().join(shaman_pairing::REMOTES_FILE);
        fs::write(&remotes_path, br#"[{"name":"desk"}]"#).unwrap();

        // 1. Transient AuthOrLock does NOT invalidate; signing recovers once unlocked.
        bridge.clear_spy();
        *bridge.sign_spy.fail_sign.lock().unwrap() = Some(PhoneEnclaveError::AuthOrLock {
            message: "phone locked".to_owned(),
        });
        assert!(matches!(
            loaded.sign(b"locked".to_vec()),
            Err(PhoneCustodyError::Blocked { .. })
        ));
        assert!(!loaded.is_invalidated());
        assert_eq!(bridge.live_key_count(), 1);
        assert_eq!(bridge.sign_count(), 1);

        *bridge.sign_spy.fail_sign.lock().unwrap() = None;
        let sig = loaded.sign(b"unlocked".to_vec()).unwrap();
        assert!(loaded.verify(b"unlocked".to_vec(), sig));
        assert_eq!(bridge.sign_count(), 2);

        // 2. Permanent chip refusal immediately invalidates, drops the hardware key handle,
        //    and fails all subsequent calls via both `sign()` and `signer()` without invoking
        //    the hardware bridge again.
        bridge.clear_spy();
        *bridge.sign_spy.fail_sign.lock().unwrap() =
            Some(PhoneEnclaveError::PermanentChipRefusal {
                message: "CryptoTokenKit -10: invalidated".to_owned(),
            });
        let err = loaded.sign(b"first-permanent".to_vec()).unwrap_err();
        assert!(
            matches!(err, PhoneCustodyError::PermanentLoss { .. }),
            "{err:?}"
        );
        assert!(loaded.is_invalidated());
        assert!(
            loaded
                .invalidation_reason()
                .as_deref()
                .is_some_and(|r| r.contains("CryptoTokenKit -10")),
            "{:?}",
            loaded.invalidation_reason()
        );
        assert_eq!(
            bridge.live_key_count(),
            0,
            "held hardware key handle must be dropped on permanent invalidation"
        );
        assert_eq!(bridge.sign_count(), 1);

        // Even if the bridge error clears, subsequent sign calls through BOTH `sign()` and
        // `signer()` fail persistently without ever touching the hardware bridge again.
        *bridge.sign_spy.fail_sign.lock().unwrap() = None;
        assert!(matches!(
            loaded.sign(b"after-invalidation".to_vec()),
            Err(PhoneCustodyError::PermanentLoss { .. })
        ));
        let signer_err = loaded.signer().sign(b"via-signer").unwrap_err();
        assert!(signer_err.is_permanent(), "{signer_err:?}");
        assert_eq!(
            bridge.sign_count(),
            1,
            "bridge must never be reinvoked once invalidated"
        );
        // Stored relationships and identity record stay intact until explicit recovery.
        assert!(remotes_path.exists());
        assert!(dir.path().join(PHONE_IDENTITY_FILE).exists());
    }

    #[test]
    fn phone_commit_replacement_propagates_corrupt_device_record_without_resetting_name() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = Arc::new(SpyPhoneBridge::default());
        let store = Arc::new(MemoryPhoneStore::default());
        let custody = PhoneIdentityCustody::new(
            dir.path().to_string_lossy().into_owned(),
            bridge.clone(),
            store.clone(),
        );

        let initial = custody.load_or_create().unwrap();
        let device_record_path = dir.path().join(RECORD_FILE);
        let remotes_path = dir.path().join(shaman_pairing::REMOTES_FILE);
        fs::write(&device_record_path, b"{ corrupt json").unwrap();
        fs::write(&remotes_path, br#"[{"name":"desk"}]"#).unwrap();

        let prepared = custody.prepare_replacement().unwrap();
        let err = custody
            .commit_replacement(prepared.clone())
            .err()
            .expect("corrupt thin-client.json must fail commit_replacement");
        assert!(
            matches!(err, PhoneCustodyError::Persistence { .. }),
            "{err:?}"
        );
        // Neither thin-client.json nor remotes.json nor phone-identity.json was overwritten.
        assert_eq!(fs::read(&device_record_path).unwrap(), b"{ corrupt json");
        assert!(remotes_path.exists());
        assert_eq!(
            custody.load_existing().unwrap().fingerprint(),
            initial.fingerprint()
        );

        // Once thin-client.json is repaired, the same prepared replacement commits cleanly.
        fs::write(&device_record_path, br#"{"name":"Saved Name"}"#).unwrap();
        let committed = custody.commit_replacement(prepared).unwrap();
        assert_ne!(committed.fingerprint(), initial.fingerprint());
        assert!(!remotes_path.exists());
        let records = Records::open(dir.path().to_path_buf()).unwrap();
        assert_eq!(records.read().unwrap().name, "Saved Name");
        assert!(records.read().unwrap().pair_again);
    }

    #[test]
    fn phone_lingering_authority_warning_has_no_capitalised_domain_terms() {
        for term in [
            "Server", "Pairing", "Relay", "Login", "Peer", "Remote", "Invite", "Notice",
        ] {
            // Allow sentence-initial "Servers" only at index 0; verify no mid-sentence domain term caps.
            assert!(
                !PHONE_LINGERING_AUTHORITY_WARNING
                    .split(|c: char| !c.is_alphanumeric())
                    .skip(1)
                    .any(|word| word == term || word.strip_suffix('s') == Some(term)),
                "{term} is capitalised in: {PHONE_LINGERING_AUTHORITY_WARNING}"
            );
        }
        assert!(PHONE_LINGERING_AUTHORITY_WARNING.contains("compromise"));
        assert!(PHONE_LINGERING_AUTHORITY_WARNING.contains("remove surviving"));
    }

    #[test]
    fn phone_recovery_interrupted_at_every_durable_step_preserves_old_marker_and_resumes_cleanly() {
        for target_step in [
            PhoneRecoveryStep::UpdateDeviceRecord,
            PhoneRecoveryStep::RemoveRemoteFiles,
            PhoneRecoveryStep::WriteIdentityRecord,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let bridge = Arc::new(SpyPhoneBridge::default());
            let store = Arc::new(MemoryPhoneStore::default());
            let custody = PhoneIdentityCustody::new(
                dir.path().to_string_lossy().into_owned(),
                bridge,
                store.clone(),
            );
            let initial = custody.load_or_create().unwrap();

            let records = Records::open(dir.path().to_path_buf()).unwrap();
            let mut device = DeviceRecord::named("Pocket iPhone".to_owned());
            device.landing =
                serde_json::from_value(serde_json::json!({ "remotes": ["desk"] })).unwrap();
            records.write(&device).unwrap();
            fs::write(
                dir.path().join(shaman_pairing::REMOTES_FILE),
                br#"[{"name":"desk"}]"#,
            )
            .unwrap();
            fs::write(
                dir.path().join(RELAYS_FILE),
                br#"[{"address":"https://r.example"}]"#,
            )
            .unwrap();
            fs::write(dir.path().join("drafts.json"), br#"{"s":"draft"}"#).unwrap();

            let prepared = custody.prepare_replacement().unwrap();
            let err = custody
                .commit_replacement_inner(prepared.clone(), &mut |step| {
                    if step == target_step {
                        Err(PhoneCustodyError::Persistence {
                            message: format!("simulated crash at {step:?}"),
                        })
                    } else {
                        Ok(())
                    }
                })
                .err()
                .expect("expected injected crash");
            assert!(matches!(err, PhoneCustodyError::Persistence { .. }));

            // Old `phone-identity.json` MUST still stand before WriteIdentityRecord finishes!
            assert_eq!(
                custody.load_existing().unwrap().fingerprint(),
                initial.fingerprint(),
                "old phone identity must stand when interrupted at {target_step:?}"
            );

            // Retry committing the SAME prepared replacement -> completes cleanly!
            let summary = custody.commit_replacement_with_summary(prepared).unwrap();
            assert_eq!(summary.old_fingerprint, Some(initial.fingerprint()));
            assert_ne!(summary.loaded.fingerprint(), initial.fingerprint());
            assert_eq!(summary.preserved_device_name, "Pocket iPhone");
            assert!(
                summary.had_relationships,
                "retry after crash at {target_step:?} must still report had_relationships"
            );
            assert_eq!(
                summary.lingering_authority_warning,
                PHONE_LINGERING_AUTHORITY_WARNING
            );
            assert!(!dir.path().join(shaman_pairing::REMOTES_FILE).exists());
            assert!(!dir.path().join(RELAYS_FILE).exists());
            assert!(!dir.path().join("drafts.json").exists());
            let final_rec = records.read().unwrap();
            assert_eq!(final_rec.name, "Pocket iPhone");
            assert_eq!(final_rec.landing, Default::default());
            assert!(final_rec.pair_again);
        }
    }

    #[test]
    fn phone_custody_refuses_load_create_or_commit_while_legacy_migration_journal_is_pending() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path()
                .join(crate::pq_migration::LEGACY_PHONE_MIGRATION_JOURNAL_FILE),
            b"{\"version\":1}",
        )
        .unwrap();
        let custody = PhoneIdentityCustody::new(
            dir.path().to_string_lossy().into_owned(),
            Arc::new(SpyPhoneBridge::default()),
            Arc::new(MemoryPhoneStore::default()),
        );
        assert!(matches!(
            custody.load_or_create(),
            Err(PhoneCustodyError::Persistence { .. })
        ));
        assert!(matches!(
            custody.load_existing(),
            Err(PhoneCustodyError::Persistence { .. })
        ));
        let prepared = custody.prepare_replacement().unwrap();
        assert!(matches!(
            custody.commit_replacement(prepared),
            Err(PhoneCustodyError::Persistence { .. })
        ));
    }

    #[test]
    fn phone_load_or_create_refuses_while_unretired_legacy_key_is_present_in_device_record() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_device = serde_json::json!({
            "name": "Legacy iPhone",
            "key": {
                "fingerprint": Fingerprint::from_bytes([0x42; 32]).to_hex(),
                "certificate": "AQID"
            }
        });
        fs::write(
            dir.path().join(RECORD_FILE),
            serde_json::to_vec_pretty(&legacy_device).unwrap(),
        )
        .unwrap();

        let custody = PhoneIdentityCustody::new(
            dir.path().to_string_lossy().into_owned(),
            Arc::new(SpyPhoneBridge::default()),
            Arc::new(MemoryPhoneStore::default()),
        );
        let err = custody
            .load_or_create()
            .err()
            .expect("load_or_create must refuse over unretired legacy key");
        assert!(matches!(err, PhoneCustodyError::Persistence { .. }));
        assert!(
            !dir.path().join(PHONE_IDENTITY_FILE).exists(),
            "no PQ phone identity may be created before legacy retirement"
        );
    }

    #[test]
    fn phone_loaded_identity_uses_bounded_hardware_scheduler_without_tokio() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = Arc::new(SpyPhoneBridge::default());
        let store = Arc::new(MemoryPhoneStore::default());
        let custody =
            PhoneIdentityCustody::new(dir.path().to_string_lossy().into_owned(), bridge, store);

        let loaded = custody.load_or_create().unwrap();
        let sig = loaded.sign(b"phone-no-tokio".to_vec()).unwrap();
        assert!(loaded.verify(b"phone-no-tokio".to_vec(), sig));

        let metrics = loaded
            .signer()
            .signing_metrics()
            .expect("phone hardware identity must use ScheduledSigner");
        assert_eq!(metrics.max_workers, 1);
        assert_eq!(metrics.spawned_workers, 1);
        assert!(metrics.local.succeeded >= 2);

        // Also proves signing works identically on a single-threaded `current_thread`
        // Tokio runtime without requiring `rt-multi-thread`.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            let pending = loaded
                .signer()
                .submit_with_context(b"phone-current-thread".to_vec(), &SignContext::local())
                .unwrap();
            let async_sig = pending.await.unwrap();
            assert!(loaded.verify(b"phone-current-thread".to_vec(), async_sig));
        });
    }

    #[test]
    fn phone_async_permanent_invalidation_with_queued_jobs_does_not_deadlock_or_report_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = Arc::new(SpyPhoneBridge::default());
        let store = Arc::new(MemoryPhoneStore::default());
        let custody = PhoneIdentityCustody::new(
            dir.path().to_string_lossy().into_owned(),
            bridge.clone(),
            store,
        );

        let loaded = custody.load_or_create().unwrap();

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        *bridge.sign_spy.gate.lock().unwrap() = Some((entered_tx, release_rx));
        *bridge.sign_spy.fail_sign.lock().unwrap() =
            Some(PhoneEnclaveError::PermanentChipRefusal {
                message: "CryptoTokenKit -10: permanently erased".to_owned(),
            });

        // Submit active + queued jobs asynchronously via `PhoneWatchedSigner`.
        // Unlike synchronous `sign()`, no caller stack holds an extra clone of
        // `ScheduledSigner` — `PhoneSignerSlot` holds the ONLY `Arc<ScheduledSigner>`,
        // so `PhoneWatchedSigner`'s invalidation listener drops the last
        // `ScheduledSigner` directly on the signing worker thread!
        let active = loaded
            .signer()
            .submit_with_context(b"phone-perm-active".to_vec(), &SignContext::local())
            .unwrap();
        entered_rx.recv().unwrap();

        let queued = loaded
            .signer()
            .submit_with_context(b"phone-perm-queued".to_vec(), &SignContext::local())
            .unwrap();

        let started = std::time::Instant::now();
        release_tx.send(()).unwrap();

        let active_err = active.wait().unwrap_err();
        let queued_err = queued.wait().unwrap_err();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "PhoneWatchedSigner invalidation must not self-deadlock for 5s (took {:?})",
            started.elapsed()
        );
        assert!(active_err.is_permanent(), "{active_err:?}");
        assert!(
            queued_err.is_permanent(),
            "queued phone job must fail with Permanent, never Shutdown/Transient: {queued_err:?}"
        );
        assert!(loaded.is_invalidated());
        assert_eq!(bridge.live_key_count(), 0);
    }

    #[test]
    fn phone_identity_replacement_clears_remote_discovery_secrets_and_keeps_device_name() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = Arc::new(SpyPhoneBridge::default());
        let store = Arc::new(MemoryPhoneStore::default());
        let custody =
            PhoneIdentityCustody::new(dir.path().to_string_lossy().into_owned(), bridge, store);

        let initial = custody.load_or_create().unwrap();
        let records = Records::open(dir.path().to_path_buf()).unwrap();
        records
            .write(&DeviceRecord::named("Synthetic Phone".to_owned()))
            .unwrap();

        let discovery_path = dir
            .path()
            .join(shaman_pairing::REMOTE_DISCOVERY_SECRETS_FILE);
        fs::write(
            &discovery_path,
            format!(
                r#"{{"version":1,"local_identity_pin":"{}","entries":[]}}"#,
                initial.fingerprint()
            ),
        )
        .unwrap();
        assert!(discovery_path.exists());

        let prepared = custody.prepare_replacement().unwrap();
        let replaced = custody.commit_replacement(prepared).unwrap();
        assert_ne!(replaced.fingerprint(), initial.fingerprint());
        assert!(
            !discovery_path.exists(),
            "phone identity replacement must delete remote-discovery-secrets.json"
        );
        assert_eq!(records.read().unwrap().name, "Synthetic Phone");
    }
}
