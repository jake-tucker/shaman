//! Post-quantum Apple Secure Enclave and macOS login keychain identity backend
//! (ADR-0115, ADR-0116, Spec #1130, #1134).
//!
//! Supports all three macOS custody tiers behind [`IdentityBackend`]:
//! - **Hardware ML-DSA-87 / ML-DSA-65** (macOS 26+): Secure Enclave key wrapped
//!   in [`AppleKeyEnvelope`] stored in the login keychain (`SecretNamespace::ServerIdentity`).
//! - **Hybrid (pre-26 Mac or explicit `--identity hybrid`)**: Secure Enclave
//!   P-256 key wrapped in [`AppleKeyEnvelope`] + 32-byte FIPS 204 ML-DSA-65 seed
//!   in the login keychain. Scheduled on one dedicated signing thread as one job
//!   under one deadline. Never uses a plaintext file.
//! - **Software ML-DSA-87**: 32-byte FIPS 204 ML-DSA-87 seed in the login
//!   keychain, preserving existing signed CLI and desktop helper sharing.
//!
//! Every Secure Enclave blob is validated through [`AppleKeyEnvelope::decode_and_verify`]
//! (magic, format, reserved bytes, length, BLAKE3 checksum, marker checksum, and
//! algorithm tag) **before** any CryptoKit initializer is selected.

use std::sync::Arc;

use shaman_identity::{
    AppleEnvelopeAlgorithm, AppleEnvelopeError, AppleKeyEnvelope, AttemptGuard, CanonicalIdentity,
    CompositeSigner, HardwareSigningJob, IdentityKind, IdentitySigner, JobFailure,
    ML_DSA_65_PUBLIC_KEY_LEN, ML_DSA_87_PUBLIC_KEY_LEN, ML_DSA_SEED_LEN, P256PublicKey,
    ScheduledSigner, SignError, Signer, SigningSchedulerConfig, SoftwareMlDsa65Signer,
    SoftwareMlDsa87Signer,
};
use shaman_macos_enclave::{
    AlgorithmSupport, Created, Error as EnclaveError, ErrorKind as EnclaveErrorKind, KeyAlgorithm,
};
use zeroize::Zeroizing;

use super::HardwareSigning;
use crate::{
    secret_store::{ItemId, SecretStore, StoreUnavailable, Stored},
    serving::{
        identity_custody::{
            BackendCreateTarget, BackendCreatedKey, BackendError, IdentityBackend,
            PermanentLossCause, ProbeStepContext, ProbeStepTick,
        },
        identity_marker::{StorageReference, expected_apple_envelope_algorithm},
        identity_selection::{
            CapabilityProbeResult, CustodyBlockCause, PlatformStorageNames, ProbeTarget,
            UnsupportedReason,
        },
    },
};

/// Whether the login keychain is there and unlocked, as a probe asks it,
/// without asking its user anything: why not, where it is not.
pub(crate) type KeychainUnlocked = Arc<dyn Fn() -> Result<(), StoreUnavailable> + Send + Sync>;

/// Injectable Secure Enclave bridge seam for post-quantum macOS custody.
///
/// Production macOS uses [`RealPqEnclave`] backed by `shaman-macos-enclave`;
/// deterministic unit tests on every platform inject a fake or spy enclave.
pub(crate) trait PqEnclave: Send + Sync + 'static {
    /// An opened Secure Enclave key handle.
    type Key: PqEnclaveKey;

    /// Whether this Mac has a Secure Enclave (`SecureEnclave.isAvailable`).
    fn is_available(&self) -> bool;

    /// Whether this Mac, running macOS version, and build SDK offer the Secure Enclave API
    /// for `algorithm` (distinguishing pre-26 macOS from a binary built without the macOS 26 SDK).
    fn algorithm_support(&self, algorithm: KeyAlgorithm) -> AlgorithmSupport;

    /// Creates a new Secure Enclave key for `algorithm`.
    fn create(&self, algorithm: KeyAlgorithm) -> Result<Created, EnclaveError>;

    /// Opens a validated raw CryptoKit blob using the exact initializer for `algorithm`.
    ///
    /// MUST ONLY be called AFTER [`AppleKeyEnvelope::decode_and_verify`] succeeds.
    fn open(&self, algorithm: KeyAlgorithm, raw_blob: &[u8]) -> Result<Self::Key, EnclaveError>;
}

/// An opened Secure Enclave key handle held exclusively on its dedicated signing thread.
pub(crate) trait PqEnclaveKey: Send + 'static {
    /// The algorithm this opened handle signs with.
    fn algorithm(&self) -> KeyAlgorithm;

    /// Raw FIPS 204 public key bytes for ML-DSA-87 (2592B) / ML-DSA-65 (1952B),
    /// or DER SubjectPublicKeyInfo for P-256 (91B).
    fn public_key(&self) -> Vec<u8>;

    /// Signs `message`: pure ML-DSA signature (empty context) or ASN.1 DER ECDSA over SHA-256.
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, EnclaveError>;
}

/// macOS post-quantum [`IdentityBackend`] combining Secure Enclave keys
/// (guarded by [`AppleKeyEnvelope`]) and the login keychain (`SecretStore`).
pub(crate) struct MacosIdentityBackend<E: PqEnclave> {
    enclave: Arc<E>,
    blobs: Arc<dyn SecretStore>,
    keychain_unlocked: KeychainUnlocked,
    signing: HardwareSigning,
}

impl<E: PqEnclave> MacosIdentityBackend<E> {
    pub(crate) fn new(
        enclave: E,
        blobs: Arc<dyn SecretStore>,
        keychain_unlocked: KeychainUnlocked,
        signing: HardwareSigning,
    ) -> Self {
        Self {
            enclave: Arc::new(enclave),
            blobs,
            keychain_unlocked,
            signing,
        }
    }

    /// Stores `bytes` under a fresh UUID item in the login keychain and reads
    /// them back to verify exact persistence, deleting the item on any failure.
    fn keep_and_verify(&self, label: &str, bytes: &[u8]) -> Result<ItemId, BackendError> {
        let item = ItemId::random();
        if let Err(err) = self.blobs.put(&item, label, bytes) {
            tracing::warn!("the login keychain could not keep an identity item: {err:#}");
            return Err(keychain_locked_error(format!(
                "the login keychain could not store the identity item: {err:#}"
            )));
        }
        let read_err = match self.blobs.get(&item) {
            Ok(Stored::Found(kept)) if kept.as_slice() == bytes => return Ok(item),
            Ok(Stored::Found(_)) => BackendError::Blocked {
                cause: CustodyBlockCause::Transient,
                detail: "the login keychain returned different bytes than were written".to_owned(),
                remediation: "Try again.".to_owned(),
            },
            Ok(Stored::NoSuchItem) => BackendError::Blocked {
                cause: CustodyBlockCause::Transient,
                detail: "the login keychain did not retain the item that was written".to_owned(),
                remediation: "Try again.".to_owned(),
            },
            Err(err) => {
                tracing::warn!("the login keychain did not read back the identity item: {err:#}");
                keychain_locked_error(format!(
                    "the login keychain could not verify the stored item: {err:#}"
                ))
            }
        };
        self.best_effort_delete_item(&item);
        Err(read_err)
    }

    fn read_keychain_item(
        &self,
        item: &ItemId,
        what: &str,
    ) -> Result<Zeroizing<Vec<u8>>, BackendError> {
        match self.blobs.get(item) {
            Ok(Stored::Found(bytes)) => Ok(bytes),
            Ok(Stored::NoSuchItem) => Err(BackendError::Blocked {
                cause: CustodyBlockCause::TemporarilyMissingDevice,
                detail: format!("the login keychain no longer holds {what} (item {item})"),
                remediation: "If your macOS login password was reset, restore the item from the \
                              renamed login keychain, or run `shaman server identity reset --yes`."
                    .to_owned(),
            }),
            Err(err) => {
                tracing::warn!("the login keychain did not give {what} (item {item}): {err:#}");
                Err(keychain_locked_error(format!(
                    "the login keychain did not answer for {what}: {err:#}"
                )))
            }
        }
    }

    fn best_effort_delete_item(&self, item: &ItemId) {
        if let Err(err) = self.blobs.delete(item) {
            tracing::warn!("could not clean up login keychain identity item {item}: {err:#}");
        }
    }

    fn probe_hardware_ml_dsa(
        &self,
        algorithm: KeyAlgorithm,
        ctx: &mut ProbeStepContext<'_>,
    ) -> CapabilityProbeResult {
        if let Some(early) = check_probe_tick(ctx) {
            return early;
        }
        if !self.enclave.is_available() {
            return CapabilityProbeResult::ConfirmedUnsupported {
                reason: UnsupportedReason::NoHardware,
                detail: "This Mac has no Secure Enclave.".to_owned(),
                remedy: None,
            };
        }
        match self.enclave.algorithm_support(algorithm) {
            AlgorithmSupport::Supported => {}
            AlgorithmSupport::NoSecureEnclave => {
                return CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::NoHardware,
                    detail: "This Mac has no Secure Enclave.".to_owned(),
                    remedy: None,
                };
            }
            AlgorithmSupport::UnsupportedOsVersion => {
                return CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::AlgorithmUnsupported,
                    detail: format!(
                        "This version of macOS does not support Secure Enclave {algorithm} \
                         (requires macOS 26 or later)."
                    ),
                    remedy: Some("Update to macOS 26 or later on a supported Mac.".to_owned()),
                };
            }
            AlgorithmSupport::MissingSdkSupport => {
                return CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::AlgorithmUnsupported,
                    detail: format!(
                        "This build of Shaman was compiled without macOS 26 SDK support for \
                         Secure Enclave {algorithm}."
                    ),
                    remedy: Some(
                        "Update or rebuild Shaman with the macOS 26 SDK or later.".to_owned(),
                    ),
                };
            }
        }
        if let Err(locked) = (self.keychain_unlocked)() {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::StoreLocked,
                detail: format!("The login keychain is locked or unavailable: {locked:#}"),
                remediation:
                    "Unlock the login keychain (`security unlock-keychain`) and try again."
                        .to_owned(),
            };
        }
        if let Some(early) = check_probe_tick(ctx) {
            return early;
        }

        // Create a temporary in-memory Secure Enclave key (never written to keychain).
        let created = match self.enclave.create(algorithm) {
            Ok(created) => created,
            Err(err) => return probe_result_from_enclave_error(algorithm, err),
        };
        if let Some(early) = check_probe_tick(ctx) {
            return early;
        }

        let key = match self.enclave.open(algorithm, &created.blob) {
            Ok(key) => key,
            Err(err) => return probe_result_from_enclave_error(algorithm, err),
        };
        if key.algorithm() != algorithm || key.public_key() != created.public_key {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: format!(
                    "The Secure Enclave reopened a different {algorithm} public key during probe."
                ),
                remediation: "Try again or check macOS security services.".to_owned(),
            };
        }
        let identity = match canonical_identity_for_ml_dsa(algorithm, &key.public_key()) {
            Ok(identity) => identity,
            Err(err) => {
                return CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::UnknownSupport,
                    detail: format!(
                        "Secure Enclave probe returned an invalid {algorithm} key: {err}"
                    ),
                    remediation: "Try again or check macOS updates.".to_owned(),
                };
            }
        };
        if let Some(early) = check_probe_tick(ctx) {
            return early;
        }

        let signature = match key.sign(ctx.challenge()) {
            Ok(sig) => sig,
            Err(err) => return probe_result_from_enclave_error(algorithm, err),
        };
        if let Some(early) = check_probe_tick(ctx) {
            return early;
        }
        if let Err(err) = identity.verify(ctx.challenge(), &signature) {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: format!(
                    "Secure Enclave {algorithm} probe challenge failed verification: {err}"
                ),
                remediation: "Try again or check macOS security services.".to_owned(),
            };
        }

        CapabilityProbeResult::Available {
            storage_label: "the Secure Enclave".to_owned(),
        }
    }

    fn probe_hybrid(&self, ctx: &mut ProbeStepContext<'_>) -> CapabilityProbeResult {
        if let Some(early) = check_probe_tick(ctx) {
            return early;
        }
        if !self.enclave.is_available() {
            return CapabilityProbeResult::ConfirmedUnsupported {
                reason: UnsupportedReason::NoHardware,
                detail: "This Mac has no Secure Enclave.".to_owned(),
                remedy: None,
            };
        }
        if let Err(locked) = (self.keychain_unlocked)() {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::StoreLocked,
                detail: format!("The login keychain is locked or unavailable: {locked:#}"),
                remediation:
                    "Unlock the login keychain (`security unlock-keychain`) and try again."
                        .to_owned(),
            };
        }
        if let Some(early) = check_probe_tick(ctx) {
            return early;
        }

        let created = match self.enclave.create(KeyAlgorithm::P256) {
            Ok(created) => created,
            Err(err) => return probe_result_from_enclave_error(KeyAlgorithm::P256, err),
        };
        if let Some(early) = check_probe_tick(ctx) {
            return early;
        }
        let p256_key = match self.enclave.open(KeyAlgorithm::P256, &created.blob) {
            Ok(key) => key,
            Err(err) => return probe_result_from_enclave_error(KeyAlgorithm::P256, err),
        };
        if p256_key.public_key() != created.public_key {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: "The Secure Enclave reopened a different P-256 public key during probe."
                    .to_owned(),
                remediation: "Try again.".to_owned(),
            };
        }
        let p256_pub = match P256PublicKey::from_spki_der(&p256_key.public_key()) {
            Ok(pk) => pk,
            Err(err) => {
                return CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::UnknownSupport,
                    detail: format!(
                        "Secure Enclave P-256 probe returned an invalid public key: {err}"
                    ),
                    remediation: "Try again.".to_owned(),
                };
            }
        };

        let (ml_dsa_65, _seed) = match SoftwareMlDsa65Signer::generate() {
            Ok(pair) => pair,
            Err(err) => {
                return CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::Transient,
                    detail: format!("could not generate temporary hybrid ML-DSA-65 key: {err}"),
                    remediation: "Try again.".to_owned(),
                };
            }
        };
        if let Some(early) = check_probe_tick(ctx) {
            return early;
        }

        let p256_key = std::sync::Mutex::new(p256_key);
        let hardware_err = Arc::new(std::sync::Mutex::new(None::<EnclaveError>));
        let hardware_err_cb = Arc::clone(&hardware_err);
        let composite = CompositeSigner::new(ml_dsa_65, p256_pub, move |m_prime| {
            p256_key
                .lock()
                .expect("probe P-256 lock")
                .sign(m_prime)
                .map_err(|err| {
                    *hardware_err_cb.lock().expect("probe hardware err lock") = Some(err.clone());
                    sign_error_from_enclave_error(err)
                })
        });
        let signer = IdentitySigner::new(composite);
        if let Err(err) = signer.self_check(ctx.challenge()) {
            if let Some(enclave_err) = hardware_err.lock().expect("probe hardware err lock").take()
            {
                return probe_result_from_enclave_error(KeyAlgorithm::P256, enclave_err);
            }
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: format!("Hybrid probe challenge failed: {err}"),
                remediation: "Try again or check macOS security services.".to_owned(),
            };
        }
        if let Some(early) = check_probe_tick(ctx) {
            return early;
        }

        CapabilityProbeResult::Available {
            storage_label: "the Secure Enclave and login keychain".to_owned(),
        }
    }

    fn probe_software_keychain(&self, ctx: &mut ProbeStepContext<'_>) -> CapabilityProbeResult {
        if let Some(early) = check_probe_tick(ctx) {
            return early;
        }
        if let Err(locked) = (self.keychain_unlocked)() {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::StoreLocked,
                detail: format!("The login keychain is locked or unavailable: {locked:#}"),
                remediation:
                    "Unlock the login keychain (`security unlock-keychain`) and try again."
                        .to_owned(),
            };
        }
        let (signer, _seed) = match SoftwareMlDsa87Signer::generate() {
            Ok(pair) => pair,
            Err(err) => {
                return CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::Transient,
                    detail: format!("could not generate temporary ML-DSA-87 key: {err}"),
                    remediation: "Try again.".to_owned(),
                };
            }
        };
        let signer = IdentitySigner::new(signer);
        if let Err(err) = signer.self_check(ctx.challenge()) {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: format!("software ML-DSA-87 probe self-check failed: {err}"),
                remediation: "Try again.".to_owned(),
            };
        }
        if let Some(early) = check_probe_tick(ctx) {
            return early;
        }

        CapabilityProbeResult::Available {
            storage_label: "the login keychain".to_owned(),
        }
    }

    fn spawn_ml_dsa_signer(
        &self,
        algorithm: KeyAlgorithm,
        raw_blob: Vec<u8>,
        expected_public_key: Option<Vec<u8>>,
    ) -> Result<IdentitySigner, BackendError> {
        let enclave = Arc::clone(&self.enclave);
        let signing = self.signing;
        let config = SigningSchedulerConfig::default()
            .with_sign_timeout(signing.sign_timeout)
            .with_busy_backoff(signing.busy_backoff);
        let worker = ScheduledSigner::try_spawn_hardware(
            move || {
                let key = enclave
                    .open(algorithm, &raw_blob)
                    .map_err(|err| backend_error_from_enclave_error(algorithm, err))?;
                if key.algorithm() != algorithm {
                    return Err(BackendError::Permanent {
                        cause: PermanentLossCause::AlgorithmMismatch,
                        detail: format!(
                            "the Secure Enclave opened {} instead of {algorithm}",
                            key.algorithm()
                        ),
                    });
                }
                let pub_bytes = key.public_key();
                if let Some(expected) = expected_public_key
                    && pub_bytes != expected
                {
                    return Err(BackendError::Blocked {
                        cause: CustodyBlockCause::Transient,
                        detail: format!(
                            "the Secure Enclave opened a different {algorithm} key than it created"
                        ),
                        remediation: "Try again.".to_owned(),
                    });
                }
                let identity = canonical_identity_for_ml_dsa(algorithm, &pub_bytes)?;
                Ok((identity, SingleEnclaveJob(key)))
            },
            config,
            |err| BackendError::Blocked {
                cause: CustodyBlockCause::Transient,
                detail: format!("could not start the hardware signing thread: {err}"),
                remediation: "Try again.".to_owned(),
            },
        )?;
        Ok(IdentitySigner::new(worker))
    }

    fn spawn_hybrid_signer(
        &self,
        raw_p256_blob: Vec<u8>,
        ml_dsa_65: SoftwareMlDsa65Signer,
        expected_p256_public_key: Option<Vec<u8>>,
    ) -> Result<IdentitySigner, BackendError> {
        let enclave = Arc::clone(&self.enclave);
        let signing = self.signing;
        let config = SigningSchedulerConfig::default()
            .with_sign_timeout(signing.sign_timeout)
            .with_busy_backoff(signing.busy_backoff);
        let worker = ScheduledSigner::try_spawn_hardware(
            move || {
                let p256_key = enclave
                    .open(KeyAlgorithm::P256, &raw_p256_blob)
                    .map_err(|err| backend_error_from_enclave_error(KeyAlgorithm::P256, err))?;
                let p256_spki = p256_key.public_key();
                if let Some(expected) = expected_p256_public_key
                    && p256_spki != expected
                {
                    return Err(BackendError::Blocked {
                        cause: CustodyBlockCause::Transient,
                        detail: "the Secure Enclave opened a different P-256 key than it created"
                            .to_owned(),
                        remediation: "Try again.".to_owned(),
                    });
                }
                let p256_pub = P256PublicKey::from_spki_der(&p256_spki).map_err(|err| {
                    BackendError::Permanent {
                        cause: PermanentLossCause::CorruptMaterial,
                        detail: format!("invalid Secure Enclave P-256 public key: {err}"),
                    }
                })?;
                let p256_key = std::sync::Mutex::new(p256_key);
                let composite = CompositeSigner::new(ml_dsa_65, p256_pub, move |m_prime| {
                    p256_key
                        .lock()
                        .expect("hybrid P-256 lock")
                        .sign(m_prime)
                        .map_err(sign_error_from_enclave_error)
                });
                let identity = composite.identity().clone();
                Ok((identity, HybridEnclaveJob(composite)))
            },
            config,
            |err| BackendError::Blocked {
                cause: CustodyBlockCause::Transient,
                detail: format!("could not start the hardware signing thread: {err}"),
                remediation: "Try again.".to_owned(),
            },
        )?;
        Ok(IdentitySigner::new(worker))
    }
}

impl<E: PqEnclave> IdentityBackend for MacosIdentityBackend<E> {
    fn platform_names(&self) -> PlatformStorageNames {
        PlatformStorageNames {
            hardware: "the Secure Enclave".to_owned(),
            hybrid: "the Secure Enclave and login keychain".to_owned(),
            software_system: "the login keychain".to_owned(),
            software_file: "an owner-only file in the data directory".to_owned(),
        }
    }

    fn is_supported_storage_platform(&self, storage: &StorageReference) -> bool {
        matches!(
            storage,
            StorageReference::MacosSecureEnclave { .. }
                | StorageReference::MacosHybrid { .. }
                | StorageReference::MacosKeychain { .. }
                | StorageReference::SoftwareFile { .. }
        )
    }

    fn probe_capability(
        &self,
        target: ProbeTarget,
        ctx: &mut ProbeStepContext<'_>,
    ) -> CapabilityProbeResult {
        match target {
            ProbeTarget::HardwareMlDsa87 => self.probe_hardware_ml_dsa(KeyAlgorithm::MlDsa87, ctx),
            ProbeTarget::HardwareMlDsa65 => self.probe_hardware_ml_dsa(KeyAlgorithm::MlDsa65, ctx),
            ProbeTarget::Hybrid => self.probe_hybrid(ctx),
            ProbeTarget::SoftwareSystem => self.probe_software_keychain(ctx),
        }
    }

    fn create(
        &self,
        target: BackendCreateTarget,
        label: &str,
    ) -> Result<BackendCreatedKey, BackendError> {
        match target {
            BackendCreateTarget::HardwareMlDsa87 | BackendCreateTarget::HardwareMlDsa65 => {
                let (key_alg, env_alg) = match target {
                    BackendCreateTarget::HardwareMlDsa87 => {
                        (KeyAlgorithm::MlDsa87, AppleEnvelopeAlgorithm::MlDsa87)
                    }
                    BackendCreateTarget::HardwareMlDsa65 => {
                        (KeyAlgorithm::MlDsa65, AppleEnvelopeAlgorithm::MlDsa65)
                    }
                    _ => unreachable!(),
                };
                if !self.enclave.is_available() {
                    return Err(BackendError::Unsupported {
                        detail: "This Mac has no Secure Enclave.".to_owned(),
                    });
                }
                match self.enclave.algorithm_support(key_alg) {
                    AlgorithmSupport::Supported => {}
                    AlgorithmSupport::NoSecureEnclave => {
                        return Err(BackendError::Unsupported {
                            detail: "This Mac has no Secure Enclave.".to_owned(),
                        });
                    }
                    AlgorithmSupport::UnsupportedOsVersion => {
                        return Err(BackendError::Unsupported {
                            detail: format!(
                                "This version of macOS does not support Secure Enclave {key_alg}."
                            ),
                        });
                    }
                    AlgorithmSupport::MissingSdkSupport => {
                        return Err(BackendError::Unsupported {
                            detail: format!(
                                "This build of Shaman was compiled without macOS 26 SDK support \
                                 for Secure Enclave {key_alg}."
                            ),
                        });
                    }
                }
                let created = self
                    .enclave
                    .create(key_alg)
                    .map_err(|err| backend_error_from_enclave_error(key_alg, err))?;
                let (envelope, envelope_checksum) =
                    AppleKeyEnvelope::encode(env_alg, &created.blob)
                        .map_err(backend_error_from_envelope_error)?;
                let item = self.keep_and_verify(label, &envelope)?;

                // Validate the persisted envelope before selecting the CryptoKit initializer.
                let validated_blob = match AppleKeyEnvelope::decode_and_verify(
                    &envelope,
                    env_alg,
                    &envelope_checksum,
                ) {
                    Ok(blob) => blob,
                    Err(err) => {
                        self.best_effort_delete_item(&item);
                        return Err(backend_error_from_envelope_error(err));
                    }
                };
                let signer = match self.spawn_ml_dsa_signer(
                    key_alg,
                    validated_blob,
                    Some(created.public_key),
                ) {
                    Ok(signer) => signer,
                    Err(err) => {
                        self.best_effort_delete_item(&item);
                        return Err(err);
                    }
                };
                Ok(BackendCreatedKey {
                    storage: StorageReference::MacosSecureEnclave {
                        item,
                        envelope_checksum,
                    },
                    signer,
                })
            }
            BackendCreateTarget::Hybrid => {
                if !self.enclave.is_available() {
                    return Err(BackendError::Unsupported {
                        detail: "This Mac has no Secure Enclave.".to_owned(),
                    });
                }
                let created_p256 = self
                    .enclave
                    .create(KeyAlgorithm::P256)
                    .map_err(|err| backend_error_from_enclave_error(KeyAlgorithm::P256, err))?;
                let (p256_envelope, p256_envelope_checksum) =
                    AppleKeyEnvelope::encode(AppleEnvelopeAlgorithm::P256, &created_p256.blob)
                        .map_err(backend_error_from_envelope_error)?;
                let (ml_dsa_65, ml_dsa_65_seed) =
                    SoftwareMlDsa65Signer::generate().map_err(|err| BackendError::Blocked {
                        cause: CustodyBlockCause::Transient,
                        detail: format!("could not generate hybrid ML-DSA-65 seed: {err}"),
                        remediation: "Try again.".to_owned(),
                    })?;

                let p256_label = format!("{label} (Secure Enclave P-256)");
                let p256_enclave_item = self.keep_and_verify(&p256_label, &p256_envelope)?;

                let mldsa_label = format!("{label} (ML-DSA-65 seed)");
                let ml_dsa_65_keychain_item =
                    match self.keep_and_verify(&mldsa_label, ml_dsa_65_seed.as_slice()) {
                        Ok(item) => item,
                        Err(err) => {
                            self.best_effort_delete_item(&p256_enclave_item);
                            return Err(err);
                        }
                    };
                drop(ml_dsa_65_seed);

                let validated_p256_blob = match AppleKeyEnvelope::decode_and_verify(
                    &p256_envelope,
                    AppleEnvelopeAlgorithm::P256,
                    &p256_envelope_checksum,
                ) {
                    Ok(blob) => blob,
                    Err(err) => {
                        self.best_effort_delete_item(&p256_enclave_item);
                        self.best_effort_delete_item(&ml_dsa_65_keychain_item);
                        return Err(backend_error_from_envelope_error(err));
                    }
                };
                let signer = match self.spawn_hybrid_signer(
                    validated_p256_blob,
                    ml_dsa_65,
                    Some(created_p256.public_key),
                ) {
                    Ok(signer) => signer,
                    Err(err) => {
                        self.best_effort_delete_item(&p256_enclave_item);
                        self.best_effort_delete_item(&ml_dsa_65_keychain_item);
                        return Err(err);
                    }
                };
                Ok(BackendCreatedKey {
                    storage: StorageReference::MacosHybrid {
                        p256_enclave_item,
                        p256_envelope_checksum,
                        ml_dsa_65_keychain_item,
                    },
                    signer,
                })
            }
            BackendCreateTarget::SoftwareSystem => {
                let (ml_dsa_87, seed) =
                    SoftwareMlDsa87Signer::generate().map_err(|err| BackendError::Blocked {
                        cause: CustodyBlockCause::Transient,
                        detail: format!("could not generate software ML-DSA-87 seed: {err}"),
                        remediation: "Try again.".to_owned(),
                    })?;
                let item = self.keep_and_verify(label, seed.as_slice())?;
                drop(seed);
                Ok(BackendCreatedKey {
                    storage: StorageReference::MacosKeychain { item },
                    signer: IdentitySigner::new(ScheduledSigner::new_software(
                        ml_dsa_87,
                        SigningSchedulerConfig::default(),
                    )),
                })
            }
        }
    }

    fn open(
        &self,
        kind: IdentityKind,
        storage: &StorageReference,
    ) -> Result<IdentitySigner, BackendError> {
        match storage {
            StorageReference::MacosSecureEnclave {
                item,
                envelope_checksum,
            } => {
                let expected_env_alg = expected_apple_envelope_algorithm(kind, storage)
                    .ok_or_else(|| BackendError::Permanent {
                        cause: PermanentLossCause::AlgorithmMismatch,
                        detail: format!(
                            "macOS Secure Enclave storage reference does not match {kind:?}"
                        ),
                    })?;
                let key_alg = match expected_env_alg {
                    AppleEnvelopeAlgorithm::MlDsa87 => KeyAlgorithm::MlDsa87,
                    AppleEnvelopeAlgorithm::MlDsa65 => KeyAlgorithm::MlDsa65,
                    AppleEnvelopeAlgorithm::P256 => {
                        return Err(BackendError::Permanent {
                            cause: PermanentLossCause::AlgorithmMismatch,
                            detail: "standalone P-256 is not permitted".to_owned(),
                        });
                    }
                };

                // Read and validate the Shaman envelope BEFORE touching CryptoKit.
                let envelope_bytes =
                    self.read_keychain_item(item, "this server's Secure Enclave identity key")?;
                let raw_blob = AppleKeyEnvelope::decode_and_verify(
                    &envelope_bytes,
                    expected_env_alg,
                    envelope_checksum,
                )
                .map_err(backend_error_from_envelope_error)?;

                if !self.enclave.is_available() {
                    return Err(BackendError::Blocked {
                        cause: CustodyBlockCause::TemporarilyMissingDevice,
                        detail: "This Mac has no accessible Secure Enclave right now.".to_owned(),
                        remediation: "Restore hardware access or reset this server's identity \
                                      explicitly."
                            .to_owned(),
                    });
                }
                match self.enclave.algorithm_support(key_alg) {
                    AlgorithmSupport::Supported => {}
                    AlgorithmSupport::NoSecureEnclave => {
                        return Err(BackendError::Blocked {
                            cause: CustodyBlockCause::TemporarilyMissingDevice,
                            detail: "This Mac has no accessible Secure Enclave right now."
                                .to_owned(),
                            remediation: "Restore hardware access or reset this server's identity \
                                          explicitly."
                                .to_owned(),
                        });
                    }
                    AlgorithmSupport::UnsupportedOsVersion => {
                        return Err(BackendError::Unsupported {
                            detail: format!(
                                "This version of macOS does not support Secure Enclave {key_alg}."
                            ),
                        });
                    }
                    AlgorithmSupport::MissingSdkSupport => {
                        return Err(BackendError::Unsupported {
                            detail: format!(
                                "This build of Shaman was compiled without macOS 26 SDK support \
                                 for Secure Enclave {key_alg}."
                            ),
                        });
                    }
                }

                self.spawn_ml_dsa_signer(key_alg, raw_blob, None)
            }
            StorageReference::MacosHybrid {
                p256_enclave_item,
                p256_envelope_checksum,
                ml_dsa_65_keychain_item,
            } => {
                if kind != IdentityKind::HybridMlDsa65EcdsaP256Sha512 {
                    return Err(BackendError::Permanent {
                        cause: PermanentLossCause::AlgorithmMismatch,
                        detail: format!("macOS hybrid storage reference does not match {kind:?}"),
                    });
                }

                // Validate the P-256 AppleKeyEnvelope and ML-DSA-65 seed BEFORE touching CryptoKit.
                let p256_envelope = self.read_keychain_item(
                    p256_enclave_item,
                    "this server's hybrid Secure Enclave P-256 key",
                )?;
                let raw_p256_blob = AppleKeyEnvelope::decode_and_verify(
                    &p256_envelope,
                    AppleEnvelopeAlgorithm::P256,
                    p256_envelope_checksum,
                )
                .map_err(backend_error_from_envelope_error)?;

                let seed_bytes = self.read_keychain_item(
                    ml_dsa_65_keychain_item,
                    "this server's hybrid ML-DSA-65 seed",
                )?;
                let seed: Zeroizing<[u8; ML_DSA_SEED_LEN]> =
                    Zeroizing::new(seed_bytes.as_slice().try_into().map_err(|_| {
                        BackendError::Permanent {
                            cause: PermanentLossCause::CorruptMaterial,
                            detail: format!(
                                "expected {ML_DSA_SEED_LEN}-byte hybrid ML-DSA-65 seed in login \
                                 keychain, found {} bytes",
                                seed_bytes.len()
                            ),
                        }
                    })?);
                drop(seed_bytes);

                if !self.enclave.is_available() {
                    return Err(BackendError::Blocked {
                        cause: CustodyBlockCause::TemporarilyMissingDevice,
                        detail: "This Mac has no accessible Secure Enclave right now.".to_owned(),
                        remediation: "Restore hardware access or reset this server's identity \
                                      explicitly."
                            .to_owned(),
                    });
                }

                let ml_dsa_65 = SoftwareMlDsa65Signer::from_seed(&seed);
                drop(seed);
                self.spawn_hybrid_signer(raw_p256_blob, ml_dsa_65, None)
            }
            StorageReference::MacosKeychain { item } => {
                if kind != IdentityKind::SoftwareMlDsa87 {
                    return Err(BackendError::Permanent {
                        cause: PermanentLossCause::AlgorithmMismatch,
                        detail: format!("macOS keychain storage reference does not match {kind:?}"),
                    });
                }
                let seed_bytes =
                    self.read_keychain_item(item, "this server's ML-DSA-87 identity seed")?;
                let seed: Zeroizing<[u8; ML_DSA_SEED_LEN]> =
                    Zeroizing::new(seed_bytes.as_slice().try_into().map_err(|_| {
                        BackendError::Permanent {
                            cause: PermanentLossCause::CorruptMaterial,
                            detail: format!(
                                "expected {ML_DSA_SEED_LEN}-byte ML-DSA-87 seed in login \
                                 keychain, found {} bytes",
                                seed_bytes.len()
                            ),
                        }
                    })?);
                drop(seed_bytes);
                let signer = SoftwareMlDsa87Signer::from_seed(&seed);
                drop(seed);
                Ok(IdentitySigner::new(ScheduledSigner::new_software(
                    signer,
                    SigningSchedulerConfig::default(),
                )))
            }
            other => Err(BackendError::Permanent {
                cause: PermanentLossCause::PlatformMismatch,
                detail: format!(
                    "macOS backend cannot open {} storage reference",
                    other.storage_name()
                ),
            }),
        }
    }

    fn delete_external(&self, storage: &StorageReference) -> Result<(), BackendError> {
        match storage {
            StorageReference::MacosSecureEnclave { item, .. }
            | StorageReference::MacosKeychain { item } => {
                self.blobs
                    .delete(item)
                    .map_err(|err| BackendError::Blocked {
                        cause: CustodyBlockCause::Transient,
                        detail: format!("could not delete login keychain item {item}: {err:#}"),
                        remediation: "Unlock the login keychain and try again.".to_owned(),
                    })
            }
            StorageReference::MacosHybrid {
                p256_enclave_item,
                ml_dsa_65_keychain_item,
                ..
            } => {
                let first = self.blobs.delete(p256_enclave_item);
                let second = self.blobs.delete(ml_dsa_65_keychain_item);
                match (first, second) {
                    (Ok(()), Ok(())) => Ok(()),
                    (Err(e1), Err(e2)) => Err(BackendError::Blocked {
                        cause: CustodyBlockCause::Transient,
                        detail: format!(
                            "could not delete hybrid login keychain items {p256_enclave_item} \
                             ({e1:#}) and {ml_dsa_65_keychain_item} ({e2:#})"
                        ),
                        remediation: "Unlock the login keychain and try again.".to_owned(),
                    }),
                    (Err(err), Ok(())) | (Ok(()), Err(err)) => Err(BackendError::Blocked {
                        cause: CustodyBlockCause::Transient,
                        detail: format!("could not delete hybrid login keychain item: {err:#}"),
                        remediation: "Unlock the login keychain and try again.".to_owned(),
                    }),
                }
            }
            other => Err(BackendError::Permanent {
                cause: PermanentLossCause::PlatformMismatch,
                detail: format!(
                    "macOS backend cannot delete {} storage reference",
                    other.storage_name()
                ),
            }),
        }
    }
}

// ---------------------------------------------------------------------------
// Dedicated single-thread hardware & hybrid signing jobs (ADR-0097, ADR-0116)
// ---------------------------------------------------------------------------

struct SingleEnclaveJob<K: PqEnclaveKey>(K);

impl<K: PqEnclaveKey> HardwareSigningJob for SingleEnclaveJob<K> {
    fn sign_attempt(
        &mut self,
        message: &[u8],
        guard: &AttemptGuard,
    ) -> Result<Vec<u8>, JobFailure> {
        guard.check()?;
        self.0
            .sign(message)
            .map_err(sign_error_from_enclave_error)
            .map_err(JobFailure::from)
    }

    fn reopen(&mut self) -> Result<(), JobFailure> {
        Ok(())
    }
}

/// Runs both halves of a macOS hybrid signature (Secure Enclave P-256 +
/// software ML-DSA-65) as a single job on the dedicated hardware thread under
/// one deadline, reusing [`CompositeSigner`]'s RFC 10073 construction and
/// strict DER ECDSA validation.
struct HybridEnclaveJob(CompositeSigner);

impl HardwareSigningJob for HybridEnclaveJob {
    fn sign_attempt(
        &mut self,
        message: &[u8],
        guard: &AttemptGuard,
    ) -> Result<Vec<u8>, JobFailure> {
        self.0
            .sign_with_guard(message, guard)
            .map_err(JobFailure::from)
    }

    fn reopen(&mut self) -> Result<(), JobFailure> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Error & key-material helpers
// ---------------------------------------------------------------------------

fn check_probe_tick(ctx: &mut ProbeStepContext<'_>) -> Option<CapabilityProbeResult> {
    match ctx.tick() {
        ProbeStepTick::Continue { .. } => None,
        ProbeStepTick::Cancelled => Some(CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::Transient,
            detail: "probe cancelled".to_owned(),
            remediation: "Retry when ready.".to_owned(),
        }),
        ProbeStepTick::TimedOut => Some(CapabilityProbeResult::TimedOut {
            detail: "probe exceeded the 10-second total budget".to_owned(),
        }),
    }
}

fn keychain_locked_error(detail: String) -> BackendError {
    BackendError::Blocked {
        cause: CustodyBlockCause::StoreLocked,
        detail,
        remediation: "Unlock the login keychain (`security unlock-keychain`) and try again."
            .to_owned(),
    }
}

fn canonical_identity_for_ml_dsa(
    algorithm: KeyAlgorithm,
    raw_public_key: &[u8],
) -> Result<CanonicalIdentity, BackendError> {
    match algorithm {
        KeyAlgorithm::MlDsa87 => {
            let key: [u8; ML_DSA_87_PUBLIC_KEY_LEN] =
                raw_public_key
                    .try_into()
                    .map_err(|_| BackendError::Permanent {
                        cause: PermanentLossCause::CorruptMaterial,
                        detail: format!(
                            "expected {ML_DSA_87_PUBLIC_KEY_LEN}-byte ML-DSA-87 public key, got {}",
                            raw_public_key.len()
                        ),
                    })?;
            Ok(CanonicalIdentity::hardware_ml_dsa_87(&key))
        }
        KeyAlgorithm::MlDsa65 => {
            let key: [u8; ML_DSA_65_PUBLIC_KEY_LEN] =
                raw_public_key
                    .try_into()
                    .map_err(|_| BackendError::Permanent {
                        cause: PermanentLossCause::CorruptMaterial,
                        detail: format!(
                            "expected {ML_DSA_65_PUBLIC_KEY_LEN}-byte ML-DSA-65 public key, got {}",
                            raw_public_key.len()
                        ),
                    })?;
            Ok(CanonicalIdentity::hardware_ml_dsa_65(&key))
        }
        KeyAlgorithm::P256 => Err(BackendError::Permanent {
            cause: PermanentLossCause::AlgorithmMismatch,
            detail: "standalone P-256 is not a valid post-quantum identity".to_owned(),
        }),
    }
}

fn backend_error_from_envelope_error(err: AppleEnvelopeError) -> BackendError {
    match err {
        AppleEnvelopeError::AlgorithmMismatch { .. } => BackendError::Permanent {
            cause: PermanentLossCause::AlgorithmMismatch,
            detail: err.to_string(),
        },
        other => BackendError::Permanent {
            cause: PermanentLossCause::CorruptMaterial,
            detail: other.to_string(),
        },
    }
}

fn probe_result_from_enclave_error(
    algorithm: KeyAlgorithm,
    err: EnclaveError,
) -> CapabilityProbeResult {
    match err.kind() {
        EnclaveErrorKind::Unavailable => CapabilityProbeResult::ConfirmedUnsupported {
            reason: UnsupportedReason::NoHardware,
            detail: err.to_string(),
            remedy: None,
        },
        EnclaveErrorKind::AlgorithmUnsupported => CapabilityProbeResult::ConfirmedUnsupported {
            reason: UnsupportedReason::AlgorithmUnsupported,
            detail: format!("Secure Enclave does not support {algorithm}: {err}"),
            remedy: Some("Update to macOS 26 or later on a supported Mac.".to_owned()),
        },
        EnclaveErrorKind::AuthOrLock => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::HardwareAuthLocked,
            detail: format!("The Secure Enclave asks for this Mac to be unlocked: {err}"),
            remediation: "Unlock this Mac and try again.".to_owned(),
        },
        EnclaveErrorKind::PermanentChipRefusal | EnclaveErrorKind::Other => {
            CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: format!(
                    "Secure Enclave {algorithm} probe returned an unexpected error: {err}"
                ),
                remediation: "Check macOS security services and try again.".to_owned(),
            }
        }
    }
}

fn backend_error_from_enclave_error(algorithm: KeyAlgorithm, err: EnclaveError) -> BackendError {
    match err.kind() {
        EnclaveErrorKind::Unavailable => BackendError::Blocked {
            cause: CustodyBlockCause::TemporarilyMissingDevice,
            detail: err.to_string(),
            remediation:
                "Restore Secure Enclave access or reset this server's identity explicitly."
                    .to_owned(),
        },
        EnclaveErrorKind::AlgorithmUnsupported => BackendError::Unsupported {
            detail: format!("This Mac's Secure Enclave does not support {algorithm}: {err}"),
        },
        EnclaveErrorKind::PermanentChipRefusal => BackendError::Permanent {
            cause: PermanentLossCause::HardwareRefusal,
            detail: format!("the Secure Enclave permanently refused the {algorithm} key: {err}"),
        },
        EnclaveErrorKind::AuthOrLock => BackendError::Blocked {
            cause: CustodyBlockCause::HardwareAuthLocked,
            detail: format!("the Secure Enclave asks for this Mac to be unlocked: {err}"),
            remediation: "Unlock this Mac and try again.".to_owned(),
        },
        EnclaveErrorKind::Other => BackendError::Blocked {
            cause: CustodyBlockCause::Transient,
            detail: format!("the Secure Enclave failed: {err}"),
            remediation: "Try again.".to_owned(),
        },
    }
}

fn sign_error_from_enclave_error(err: EnclaveError) -> SignError {
    match err.kind() {
        EnclaveErrorKind::PermanentChipRefusal => SignError::permanent(format!(
            "the Secure Enclave permanently refused the key: {err}"
        )),
        EnclaveErrorKind::AuthOrLock => SignError::transient(format!(
            "the Secure Enclave asks for this Mac to be unlocked: {err}"
        )),
        EnclaveErrorKind::Unavailable
        | EnclaveErrorKind::AlgorithmUnsupported
        | EnclaveErrorKind::Other => {
            SignError::transient(format!("the Secure Enclave failed: {err}"))
        }
    }
}

// ---------------------------------------------------------------------------
// Production macOS bridge adapter
// ---------------------------------------------------------------------------

/// This Mac's real Secure Enclave through `shaman-macos-enclave`.
#[cfg(target_os = "macos")]
pub(crate) struct RealPqEnclave;

#[cfg(target_os = "macos")]
impl PqEnclave for RealPqEnclave {
    type Key = shaman_macos_enclave::Key;

    fn is_available(&self) -> bool {
        shaman_macos_enclave::is_available()
    }

    fn algorithm_support(&self, algorithm: KeyAlgorithm) -> AlgorithmSupport {
        shaman_macos_enclave::algorithm_support(algorithm)
    }

    fn create(&self, algorithm: KeyAlgorithm) -> Result<Created, EnclaveError> {
        shaman_macos_enclave::create_for(algorithm)
    }

    fn open(&self, algorithm: KeyAlgorithm, raw_blob: &[u8]) -> Result<Self::Key, EnclaveError> {
        shaman_macos_enclave::Key::open_for(algorithm, raw_blob)
    }
}

#[cfg(target_os = "macos")]
impl PqEnclaveKey for shaman_macos_enclave::Key {
    fn algorithm(&self) -> KeyAlgorithm {
        shaman_macos_enclave::Key::algorithm(self)
    }

    fn public_key(&self) -> Vec<u8> {
        shaman_macos_enclave::Key::public_key(self).to_vec()
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, EnclaveError> {
        shaman_macos_enclave::Key::sign(self, message)
    }
}

/// Builds the production macOS [`IdentityBackend`] using this Mac's Secure
/// Enclave and the user's login keychain (`SecretNamespace::ServerIdentity`),
/// preserving signed CLI and desktop helper sharing.
#[cfg(target_os = "macos")]
pub(crate) fn platform_macos_identity_backend(
    signing: HardwareSigning,
) -> Arc<dyn IdentityBackend> {
    use crate::secret_store::{SecretNamespace, login_keychain_unlocked, platform_secret_store};

    Arc::new(MacosIdentityBackend::new(
        RealPqEnclave,
        platform_secret_store(SecretNamespace::ServerIdentity),
        Arc::new(login_keychain_unlocked),
        signing,
    ))
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
        time::Duration,
    };

    use super::*;
    use crate::{
        secret_store::FakeSecretStore,
        serving::{
            identity_custody::{
                Clock, CustodyFailure, IdentityCustody, IdentityCustodyConfig, IdentityRecordState,
                InstallMode, OsChallengeSource, PROBE_LONG_WAIT_NOTICE_AT, PROBE_SLOW_NOTICE_AT,
                PrepareRequest, ProbeCancellation, ProbeOutcome, ProbeWaitStage,
                RecoveryDisposition,
            },
            identity_marker::IdentityMarker,
            identity_policy::PqIdentityPolicy,
            identity_selection::{
                IdentityBuildKind, IdentityControls, InteractionMode, SelectedTarget,
                SelectionDecision, StrategyControl,
            },
            p256_der::p256_spki_from_xy,
        },
    };
    use ring::{
        rand::SystemRandom,
        signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair as _},
    };

    const CHIP_LEN: usize = 16;

    /// Deterministic fake Secure Enclave supporting ML-DSA-87, ML-DSA-65, and P-256
    /// with full spy recording of every `open(algorithm, raw_blob)` invocation.
    struct SpyFakeEnclave {
        chip: [u8; CHIP_LEN],
        available: AtomicBool,
        supports_87: AtomicBool,
        supports_65: AtomicBool,
        missing_ml_dsa_sdk: AtomicBool,
        fail_create: Mutex<Option<EnclaveErrorKind>>,
        fail_open: Mutex<Option<EnclaveErrorKind>>,
        fail_sign: Mutex<Option<EnclaveErrorKind>>,
        corrupt_signature: AtomicBool,
        sign_gate: Mutex<Option<mpsc::Receiver<()>>>,
        open_calls: Mutex<Vec<(KeyAlgorithm, Vec<u8>)>>,
        create_calls: Mutex<Vec<KeyAlgorithm>>,
    }

    impl Default for SpyFakeEnclave {
        fn default() -> Self {
            Self {
                chip: *uuid::Uuid::new_v4().as_bytes(),
                available: AtomicBool::new(true),
                supports_87: AtomicBool::new(true),
                supports_65: AtomicBool::new(true),
                missing_ml_dsa_sdk: AtomicBool::new(false),
                fail_create: Mutex::default(),
                fail_open: Mutex::default(),
                fail_sign: Mutex::default(),
                corrupt_signature: AtomicBool::new(false),
                sign_gate: Mutex::default(),
                open_calls: Mutex::default(),
                create_calls: Mutex::default(),
            }
        }
    }

    impl SpyFakeEnclave {
        fn pre_26_mac() -> Self {
            let enclave = Self::default();
            enclave.supports_87.store(false, Ordering::SeqCst);
            enclave.supports_65.store(false, Ordering::SeqCst);
            enclave
        }

        fn built_without_macos_26_sdk() -> Self {
            let enclave = Self::default();
            enclave.missing_ml_dsa_sdk.store(true, Ordering::SeqCst);
            enclave
        }

        fn open_call_count(&self) -> usize {
            self.open_calls.lock().unwrap().len()
        }

        fn clear_spy(&self) {
            self.open_calls.lock().unwrap().clear();
            self.create_calls.lock().unwrap().clear();
        }
    }

    enum FakeKeyMaterial {
        MlDsa87(Box<SoftwareMlDsa87Signer>),
        MlDsa65(Box<SoftwareMlDsa65Signer>),
        P256(Box<EcdsaKeyPair>),
    }

    struct SpyFakeKey {
        algorithm: KeyAlgorithm,
        material: FakeKeyMaterial,
        foreign: bool,
        enclave: Arc<SpyFakeEnclave>,
    }

    impl PqEnclave for Arc<SpyFakeEnclave> {
        type Key = SpyFakeKey;

        fn is_available(&self) -> bool {
            self.available.load(Ordering::SeqCst)
        }

        fn algorithm_support(&self, algorithm: KeyAlgorithm) -> AlgorithmSupport {
            if !self.is_available() {
                return AlgorithmSupport::NoSecureEnclave;
            }
            match algorithm {
                KeyAlgorithm::P256 => AlgorithmSupport::Supported,
                KeyAlgorithm::MlDsa87 => {
                    if self.missing_ml_dsa_sdk.load(Ordering::SeqCst) {
                        AlgorithmSupport::MissingSdkSupport
                    } else if self.supports_87.load(Ordering::SeqCst) {
                        AlgorithmSupport::Supported
                    } else {
                        AlgorithmSupport::UnsupportedOsVersion
                    }
                }
                KeyAlgorithm::MlDsa65 => {
                    if self.missing_ml_dsa_sdk.load(Ordering::SeqCst) {
                        AlgorithmSupport::MissingSdkSupport
                    } else if self.supports_65.load(Ordering::SeqCst) {
                        AlgorithmSupport::Supported
                    } else {
                        AlgorithmSupport::UnsupportedOsVersion
                    }
                }
            }
        }

        fn create(&self, algorithm: KeyAlgorithm) -> Result<Created, EnclaveError> {
            self.create_calls.lock().unwrap().push(algorithm);
            if !self.is_available() {
                return Err(EnclaveError::new(
                    EnclaveErrorKind::Unavailable,
                    0,
                    "no Secure Enclave",
                ));
            }
            if !self.algorithm_support(algorithm).is_supported() {
                return Err(EnclaveError::new(
                    EnclaveErrorKind::AlgorithmUnsupported,
                    -4,
                    format!("{algorithm} unsupported on this macOS"),
                ));
            }
            if let Some(kind) = *self.fail_create.lock().unwrap() {
                return Err(EnclaveError::new(
                    kind,
                    -1,
                    format!("injected create {kind:?}"),
                ));
            }
            let mut blob = Vec::new();
            blob.extend_from_slice(&self.chip);
            blob.push(algorithm as u8);
            let public_key = match algorithm {
                KeyAlgorithm::MlDsa87 => {
                    let (signer, seed) = SoftwareMlDsa87Signer::generate().unwrap();
                    blob.extend_from_slice(seed.as_slice());
                    signer.public_key_bytes().to_vec()
                }
                KeyAlgorithm::MlDsa65 => {
                    let (signer, seed) = SoftwareMlDsa65Signer::generate().unwrap();
                    blob.extend_from_slice(seed.as_slice());
                    signer.public_key_bytes().to_vec()
                }
                KeyAlgorithm::P256 => {
                    let key = rcgen::KeyPair::generate().unwrap();
                    blob.extend_from_slice(&key.serialize_der());
                    rcgen::PublicKeyData::subject_public_key_info(&key)
                }
            };
            Ok(Created { blob, public_key })
        }

        fn open(
            &self,
            algorithm: KeyAlgorithm,
            raw_blob: &[u8],
        ) -> Result<SpyFakeKey, EnclaveError> {
            self.open_calls
                .lock()
                .unwrap()
                .push((algorithm, raw_blob.to_vec()));
            if !self.is_available() {
                return Err(EnclaveError::new(
                    EnclaveErrorKind::Unavailable,
                    0,
                    "no Secure Enclave",
                ));
            }
            if !self.algorithm_support(algorithm).is_supported() {
                return Err(EnclaveError::new(
                    EnclaveErrorKind::AlgorithmUnsupported,
                    -4,
                    format!("{algorithm} unsupported on this macOS"),
                ));
            }
            if let Some(kind) = *self.fail_open.lock().unwrap() {
                return Err(EnclaveError::new(
                    kind,
                    -3,
                    format!("injected open {kind:?}"),
                ));
            }
            let refused = || {
                EnclaveError::new(
                    EnclaveErrorKind::PermanentChipRefusal,
                    -3,
                    "CryptoTokenKit -3: corrupted objectID",
                )
            };
            let (chip, rest) = raw_blob.split_at_checked(CHIP_LEN).ok_or_else(refused)?;
            let (&alg_byte, key_bytes) = rest.split_first().ok_or_else(refused)?;
            // Mirror real CryptoKit's danger: opening a blob with the wrong initializer must never happen!
            assert_eq!(
                alg_byte, algorithm as u8,
                "BUG: raw blob for alg {alg_byte} reached CryptoKit initializer for {algorithm:?}!"
            );
            let material = match algorithm {
                KeyAlgorithm::MlDsa87 => {
                    let seed: [u8; ML_DSA_SEED_LEN] =
                        key_bytes.try_into().map_err(|_| refused())?;
                    FakeKeyMaterial::MlDsa87(Box::new(SoftwareMlDsa87Signer::from_seed(&seed)))
                }
                KeyAlgorithm::MlDsa65 => {
                    let seed: [u8; ML_DSA_SEED_LEN] =
                        key_bytes.try_into().map_err(|_| refused())?;
                    FakeKeyMaterial::MlDsa65(Box::new(SoftwareMlDsa65Signer::from_seed(&seed)))
                }
                KeyAlgorithm::P256 => FakeKeyMaterial::P256(Box::new(
                    EcdsaKeyPair::from_pkcs8(
                        &ECDSA_P256_SHA256_ASN1_SIGNING,
                        key_bytes,
                        &SystemRandom::new(),
                    )
                    .map_err(|_| refused())?,
                )),
            };
            Ok(SpyFakeKey {
                algorithm,
                material,
                foreign: chip != self.chip,
                enclave: Arc::clone(self),
            })
        }
    }

    impl PqEnclaveKey for SpyFakeKey {
        fn algorithm(&self) -> KeyAlgorithm {
            self.algorithm
        }

        fn public_key(&self) -> Vec<u8> {
            match &self.material {
                FakeKeyMaterial::MlDsa87(s) => s.public_key_bytes().to_vec(),
                FakeKeyMaterial::MlDsa65(s) => s.public_key_bytes().to_vec(),
                FakeKeyMaterial::P256(s) => {
                    let uncompressed = s.public_key().as_ref();
                    let x: [u8; 32] = uncompressed[1..33].try_into().unwrap();
                    let y: [u8; 32] = uncompressed[33..65].try_into().unwrap();
                    p256_spki_from_xy(&x, &y).to_vec()
                }
            }
        }

        fn sign(&self, message: &[u8]) -> Result<Vec<u8>, EnclaveError> {
            if let Some(gate) = self.enclave.sign_gate.lock().unwrap().take() {
                let _ = gate.recv();
            }
            if let Some(kind) = *self.enclave.fail_sign.lock().unwrap() {
                return Err(EnclaveError::new(
                    kind,
                    -9,
                    format!("injected sign {kind:?}"),
                ));
            }
            if self.foreign {
                return Err(EnclaveError::new(
                    EnclaveErrorKind::PermanentChipRefusal,
                    -3,
                    "CryptoTokenKit -3: foreign chip blob",
                ));
            }
            let mut sig = match &self.material {
                FakeKeyMaterial::MlDsa87(s) => s.sign_pure(message).unwrap().to_vec(),
                FakeKeyMaterial::MlDsa65(s) => s.sign_pure(message).unwrap().to_vec(),
                FakeKeyMaterial::P256(s) => s
                    .sign(&SystemRandom::new(), message)
                    .unwrap()
                    .as_ref()
                    .to_vec(),
            };
            if self.enclave.corrupt_signature.load(Ordering::SeqCst) {
                sig[0] ^= 0xff;
            }
            Ok(sig)
        }
    }

    struct SteppingClock {
        step: Duration,
        elapsed: Mutex<Duration>,
    }

    impl Clock for SteppingClock {
        fn now(&self) -> Duration {
            let mut guard = self.elapsed.lock().unwrap();
            let current = *guard;
            *guard += self.step;
            current
        }
    }

    fn custody_for(
        dir: &std::path::Path,
        enclave: &Arc<SpyFakeEnclave>,
        blobs: &Arc<FakeSecretStore>,
        unlocked: &Arc<AtomicBool>,
        sign_timeout: Duration,
    ) -> IdentityCustody {
        let unlocked = Arc::clone(unlocked);
        let backend = Arc::new(MacosIdentityBackend::new(
            Arc::clone(enclave),
            blobs.clone(),
            Arc::new(move || {
                if unlocked.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("login keychain is locked").into())
                }
            }),
            HardwareSigning {
                sign_timeout,
                busy_backoff: Duration::from_millis(1),
            },
        ));
        IdentityCustody::new(IdentityCustodyConfig::new(
            dir.to_path_buf(),
            "test",
            true,
            backend,
        ))
    }

    /// Bridge spy proves damaged headers, bad checksums, marker checksum mismatches,
    /// swapped algorithm tags, and raw/wrong blobs are ALL rejected BEFORE CryptoKit
    /// `open` is ever invoked (zero calls to the bridge).
    #[test]
    fn bridge_spy_rejects_damaged_and_swapped_envelopes_before_cryptokit() {
        let dir = tempfile::tempdir().unwrap();
        let enclave = Arc::new(SpyFakeEnclave::default());
        let blobs = Arc::new(FakeSecretStore::default());
        let unlocked = Arc::new(AtomicBool::new(true));
        let custody = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );

        let prepared = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa87,
                grants_consent: None,
            })
            .unwrap();
        let verified = custody.verify(prepared).unwrap();
        let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
        let StorageReference::MacosSecureEnclave {
            item,
            envelope_checksum,
        } = installed.loaded.marker.marker.storage.clone()
        else {
            panic!("expected MacosSecureEnclave");
        };
        let Stored::Found(good_envelope) = blobs.get(&item).unwrap() else {
            panic!("expected stored envelope");
        };

        // Create a valid ML-DSA-65 envelope to test swapped algorithms.
        let other_65 = enclave.create(KeyAlgorithm::MlDsa65).unwrap();
        let (env_65, checksum_65) =
            AppleKeyEnvelope::encode(AppleEnvelopeAlgorithm::MlDsa65, &other_65.blob).unwrap();

        let bad_cases: Vec<(&str, Vec<u8>, Option<String>, PermanentLossCause)> = vec![
            (
                "damaged magic header",
                {
                    let mut b = good_envelope.to_vec();
                    b[0] ^= 0xff;
                    b
                },
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "unsupported envelope format",
                {
                    let mut b = good_envelope.to_vec();
                    b[4] = 0x02;
                    b
                },
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "nonzero reserved bytes",
                {
                    let mut b = good_envelope.to_vec();
                    b[6] = 0x01;
                    b
                },
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "truncated envelope",
                good_envelope[..good_envelope.len() - 1].to_vec(),
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "trailing bytes",
                {
                    let mut b = good_envelope.to_vec();
                    b.push(0xaa);
                    b
                },
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "flipped blob byte (checksum mismatch)",
                {
                    let mut b = good_envelope.to_vec();
                    b[14] ^= 0x01;
                    b
                },
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "raw un-enveloped CryptoKit blob",
                other_65.blob.clone(),
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "swapped 65 envelope without updating marker checksum",
                env_65.clone(),
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "swapped 65 envelope with updated marker checksum (algorithm tag mismatch)",
                env_65,
                Some(checksum_65),
                PermanentLossCause::AlgorithmMismatch,
            ),
        ];

        let marker_path = dir.path().join("server-identity.json");
        let original_marker_bytes = std::fs::read(&marker_path).unwrap();

        for (label, tampered_blob, override_checksum, expected_cause) in bad_cases {
            // Reset marker and store tampered blob.
            if let Some(new_cs) = override_checksum {
                let mut marker = installed.loaded.marker.marker.clone();
                marker.storage = StorageReference::MacosSecureEnclave {
                    item,
                    envelope_checksum: new_cs,
                };
                std::fs::write(&marker_path, marker.to_json_bytes().unwrap()).unwrap();
            } else {
                std::fs::write(&marker_path, &original_marker_bytes).unwrap();
            }
            blobs.put(&item, "tampered", &tampered_blob).unwrap();

            // Fresh IdentityCustody (simulated restart) with zeroed spy counter.
            enclave.clear_spy();
            let restarted = custody_for(
                dir.path(),
                &enclave,
                &blobs,
                &unlocked,
                Duration::from_secs(5),
            );
            let err = restarted.load().err().unwrap_or_else(|| {
                panic!("case {label:?} must fail to load");
            });
            assert_eq!(
                enclave.open_call_count(),
                0,
                "case {label:?} invoked CryptoKit open before envelope rejection!"
            );
            match err {
                CustodyFailure::Problem(problem) => {
                    assert_eq!(
                        problem.disposition,
                        RecoveryDisposition::ConfirmedPermanentLoss,
                        "{label}: {problem:?}"
                    );
                    assert_eq!(
                        problem.permanent_cause,
                        Some(expected_cause),
                        "{label}: {problem:?}"
                    );
                }
                other => panic!("{label}: unexpected error {other:?}"),
            }
        }

        // Restore good marker + envelope and verify clean reload works.
        std::fs::write(&marker_path, &original_marker_bytes).unwrap();
        blobs.put(&item, "good", &good_envelope).unwrap();
        assert_eq!(envelope_checksum.len(), 64);
        enclave.clear_spy();
        let restarted = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );
        let loaded = restarted.load().unwrap();
        assert_eq!(loaded.fingerprint(), installed.loaded.fingerprint());
        assert_eq!(enclave.open_call_count(), 1);
    }

    /// Bridge spy for `MacosHybrid` proves damaged headers, bad checksums, marker checksum
    /// mismatches, raw blobs, and ML-DSA-87 / ML-DSA-65 envelopes swapped into the hybrid P-256
    /// slot (as well as corrupt ML-DSA-65 seeds) are ALL rejected BEFORE CryptoKit `open(P256)`
    /// is ever invoked.
    #[test]
    fn hybrid_bridge_spy_rejects_damaged_and_swapped_p256_envelopes_before_cryptokit() {
        let dir = tempfile::tempdir().unwrap();
        let enclave = Arc::new(SpyFakeEnclave::default());
        let blobs = Arc::new(FakeSecretStore::default());
        let unlocked = Arc::new(AtomicBool::new(true));
        let custody = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );

        let prepared = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let verified = custody.verify(prepared).unwrap();
        let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
        let StorageReference::MacosHybrid {
            p256_enclave_item,
            p256_envelope_checksum,
            ml_dsa_65_keychain_item,
        } = installed.loaded.marker.marker.storage.clone()
        else {
            panic!("expected MacosHybrid");
        };
        let Stored::Found(good_p256_envelope) = blobs.get(&p256_enclave_item).unwrap() else {
            panic!("expected stored hybrid P-256 envelope");
        };
        let Stored::Found(good_ml_dsa_65_seed) = blobs.get(&ml_dsa_65_keychain_item).unwrap()
        else {
            panic!("expected stored hybrid ML-DSA-65 seed");
        };

        // Genuine ML-DSA-87 and ML-DSA-65 envelopes to swap into the hybrid P-256 slot.
        let other_87 = enclave.create(KeyAlgorithm::MlDsa87).unwrap();
        let (env_87, checksum_87) =
            AppleKeyEnvelope::encode(AppleEnvelopeAlgorithm::MlDsa87, &other_87.blob).unwrap();
        let other_65 = enclave.create(KeyAlgorithm::MlDsa65).unwrap();
        let (env_65, checksum_65) =
            AppleKeyEnvelope::encode(AppleEnvelopeAlgorithm::MlDsa65, &other_65.blob).unwrap();

        let bad_cases: Vec<(&str, Vec<u8>, Option<String>, PermanentLossCause)> = vec![
            (
                "hybrid P-256 damaged magic header",
                {
                    let mut b = good_p256_envelope.to_vec();
                    b[0] ^= 0xff;
                    b
                },
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "hybrid P-256 unsupported format",
                {
                    let mut b = good_p256_envelope.to_vec();
                    b[4] = 0x02;
                    b
                },
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "hybrid P-256 flipped blob byte (checksum mismatch)",
                {
                    let mut b = good_p256_envelope.to_vec();
                    b[14] ^= 0x01;
                    b
                },
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "hybrid P-256 truncated envelope",
                good_p256_envelope[..good_p256_envelope.len() - 1].to_vec(),
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "hybrid P-256 raw un-enveloped blob",
                other_87.blob.clone(),
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "swapped ML-DSA-87 envelope into hybrid P-256 without marker checksum update",
                env_87.clone(),
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "swapped ML-DSA-87 envelope into hybrid P-256 with updated marker checksum",
                env_87,
                Some(checksum_87),
                PermanentLossCause::AlgorithmMismatch,
            ),
            (
                "swapped ML-DSA-65 envelope into hybrid P-256 without marker checksum update",
                env_65.clone(),
                None,
                PermanentLossCause::CorruptMaterial,
            ),
            (
                "swapped ML-DSA-65 envelope into hybrid P-256 with updated marker checksum",
                env_65,
                Some(checksum_65),
                PermanentLossCause::AlgorithmMismatch,
            ),
        ];

        let marker_path = dir.path().join("server-identity.json");
        let original_marker_bytes = std::fs::read(&marker_path).unwrap();

        for (label, tampered_blob, override_checksum, expected_cause) in bad_cases {
            if let Some(new_cs) = override_checksum {
                let mut marker = installed.loaded.marker.marker.clone();
                marker.storage = StorageReference::MacosHybrid {
                    p256_enclave_item,
                    p256_envelope_checksum: new_cs,
                    ml_dsa_65_keychain_item,
                };
                std::fs::write(&marker_path, marker.to_json_bytes().unwrap()).unwrap();
            } else {
                std::fs::write(&marker_path, &original_marker_bytes).unwrap();
            }
            blobs
                .put(&p256_enclave_item, "tampered", &tampered_blob)
                .unwrap();

            enclave.clear_spy();
            let restarted = custody_for(
                dir.path(),
                &enclave,
                &blobs,
                &unlocked,
                Duration::from_secs(5),
            );
            let err = restarted.load().err().unwrap_or_else(|| {
                panic!("case {label:?} must fail to load");
            });
            assert_eq!(
                enclave.open_call_count(),
                0,
                "case {label:?} invoked CryptoKit open before envelope rejection!"
            );
            match err {
                CustodyFailure::Problem(problem) => {
                    assert_eq!(
                        problem.disposition,
                        RecoveryDisposition::ConfirmedPermanentLoss,
                        "{label}: {problem:?}"
                    );
                    assert_eq!(
                        problem.permanent_cause,
                        Some(expected_cause),
                        "{label}: {problem:?}"
                    );
                }
                other => panic!("{label}: unexpected error {other:?}"),
            }
        }

        // Corrupt ML-DSA-65 seed length must also reject BEFORE calling CryptoKit open(P256).
        std::fs::write(&marker_path, &original_marker_bytes).unwrap();
        blobs
            .put(&p256_enclave_item, "good", &good_p256_envelope)
            .unwrap();
        blobs
            .put(&ml_dsa_65_keychain_item, "short-seed", &[0u8; 16])
            .unwrap();
        enclave.clear_spy();
        let restarted = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );
        let err = restarted.load().err().unwrap();
        assert_eq!(enclave.open_call_count(), 0);
        assert!(matches!(
            err,
            CustodyFailure::Problem(ref p)
                if p.permanent_cause == Some(PermanentLossCause::CorruptMaterial)
        ));

        // Restore both halves and verify clean reload works.
        blobs
            .put(&ml_dsa_65_keychain_item, "good-seed", &good_ml_dsa_65_seed)
            .unwrap();
        assert_eq!(p256_envelope_checksum.len(), 64);
        enclave.clear_spy();
        let restarted = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );
        let loaded = restarted.load().unwrap();
        assert_eq!(loaded.fingerprint(), installed.loaded.fingerprint());
        assert_eq!(enclave.open_call_count(), 1);
    }

    /// Hybrid probe classifies structured `EnclaveErrorKind` from the P-256 signing half without
    /// string matching, and `PqHardwareWorker` reports timeout (never "thread ended") when a
    /// queued or late request expires past its deadline.
    #[test]
    fn hybrid_probe_classifies_enclave_error_kind_and_worker_reports_timeout_accurately() {
        let dir = tempfile::tempdir().unwrap();
        let enclave = Arc::new(SpyFakeEnclave::pre_26_mac());
        let blobs = Arc::new(FakeSecretStore::default());
        let unlocked = Arc::new(AtomicBool::new(true));
        let custody = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_millis(60),
        );

        let hybrid_controls = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: Some(StrategyControl::Hybrid),
            software_store: None,
            interaction: InteractionMode::Unattended,
        };

        // AuthOrLock during hybrid P-256 signing -> Blocked(HardwareAuthLocked).
        *enclave.fail_sign.lock().unwrap() = Some(EnclaveErrorKind::AuthOrLock);
        let ProbeOutcome::Completed(report) =
            custody.probe(&hybrid_controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("probe completes");
        };
        assert!(
            matches!(
                report.capabilities.hybrid,
                Some(CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::HardwareAuthLocked,
                    ..
                })
            ),
            "{:?}",
            report.capabilities.hybrid
        );

        // Unavailable during hybrid P-256 signing -> ConfirmedUnsupported(NoHardware).
        *enclave.fail_sign.lock().unwrap() = Some(EnclaveErrorKind::Unavailable);
        let ProbeOutcome::Completed(report) =
            custody.probe(&hybrid_controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("probe completes");
        };
        assert!(
            matches!(
                report.capabilities.hybrid,
                Some(CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::NoHardware,
                    ..
                })
            ),
            "{:?}",
            report.capabilities.hybrid
        );
        *enclave.fail_sign.lock().unwrap() = None;

        // Queued request that expires while an earlier slow request holds the worker MUST report
        // timeout ("did not sign within"), never "the hardware signing thread ended without answering".
        let prepared = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let verified = custody.verify(prepared).unwrap();
        let installed = custody.install(verified, InstallMode::FirstUse).unwrap();

        let (release, gate) = mpsc::channel();
        *enclave.sign_gate.lock().unwrap() = Some(gate);
        let signer_a = installed.loaded.signer.clone();
        let signer_b = installed.loaded.signer.clone();
        let first = thread::spawn(move || signer_a.sign(b"blocking"));
        thread::sleep(Duration::from_millis(10));
        let second = thread::spawn(move || signer_b.sign(b"queued-expired"));
        let err_a = first.join().unwrap().unwrap_err();
        let err_b = second.join().unwrap().unwrap_err();
        release.send(()).unwrap();
        assert!(
            err_a.is_transient()
                && (err_a.message().contains("timed out")
                    || err_a.message().contains("deadline expired")),
            "first request error: {err_a:?}"
        );
        assert!(
            err_b.is_transient()
                && (err_b.message().contains("timed out")
                    || err_b.message().contains("deadline expired"))
                && !err_b.message().contains("ended"),
            "expired queued request must report timeout, not thread exit: {err_b:?}"
        );
    }

    /// Same-algorithm substitutions (valid envelope + matching algorithm + updated envelope
    /// checksum, but a different key or a broken private key) are caught by whole 32-byte
    /// fingerprint verification and fresh local challenge verification.
    #[test]
    fn same_algorithm_substitutions_are_caught_by_pin_and_local_challenge() {
        let dir = tempfile::tempdir().unwrap();
        let enclave = Arc::new(SpyFakeEnclave::default());
        let blobs = Arc::new(FakeSecretStore::default());
        let unlocked = Arc::new(AtomicBool::new(true));
        let custody = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );

        let prepared = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa87,
                grants_consent: None,
            })
            .unwrap();
        let verified = custody.verify(prepared).unwrap();
        let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
        let StorageReference::MacosSecureEnclave { item, .. } =
            installed.loaded.marker.marker.storage.clone()
        else {
            panic!("expected MacosSecureEnclave");
        };
        let marker_path = dir.path().join("server-identity.json");
        let original_marker = installed.loaded.marker.marker.clone();
        let Stored::Found(original_envelope) = blobs.get(&item).unwrap() else {
            panic!("expected stored envelope");
        };

        // 1. Substitute a DIFFERENT ML-DSA-87 key with a matching envelope checksum -> pin check rejects!
        let substitute = enclave.create(KeyAlgorithm::MlDsa87).unwrap();
        let (sub_env, sub_cs) =
            AppleKeyEnvelope::encode(AppleEnvelopeAlgorithm::MlDsa87, &substitute.blob).unwrap();
        blobs.put(&item, "sub", &sub_env).unwrap();
        let mut marker_with_sub_cs = original_marker.clone();
        marker_with_sub_cs.storage = StorageReference::MacosSecureEnclave {
            item,
            envelope_checksum: sub_cs,
        };
        std::fs::write(&marker_path, marker_with_sub_cs.to_json_bytes().unwrap()).unwrap();

        let restarted = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );
        let err = restarted.load().err().unwrap();
        assert!(
            matches!(
                err,
                CustodyFailure::Problem(ref p)
                    if p.permanent_cause == Some(PermanentLossCause::FingerprintMismatch)
            ),
            "expected FingerprintMismatch, got {err:?}"
        );

        // 2. Restore original key, but inject corrupted signature -> pin matches, fresh local challenge rejects!
        blobs.put(&item, "orig", &original_envelope).unwrap();
        std::fs::write(&marker_path, original_marker.to_json_bytes().unwrap()).unwrap();
        enclave.corrupt_signature.store(true, Ordering::SeqCst);
        let restarted = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );
        let err = restarted.load().err().unwrap();
        assert!(
            matches!(
                err,
                CustodyFailure::Problem(ref p)
                    if p.permanent_cause == Some(PermanentLossCause::CorruptMaterial)
            ),
            "expected CorruptMaterial from challenge failure, got {err:?}"
        );
        enclave.corrupt_signature.store(false, Ordering::SeqCst);

        // 3. Hybrid ML-DSA-65 seed substitution is caught by whole 32-byte pin check.
        let hybrid_dir = tempfile::tempdir().unwrap();
        let hybrid_custody = custody_for(
            hybrid_dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );
        let hp = hybrid_custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let hv = hybrid_custody.verify(hp).unwrap();
        let hi = hybrid_custody.install(hv, InstallMode::FirstUse).unwrap();
        let StorageReference::MacosHybrid {
            ml_dsa_65_keychain_item,
            ..
        } = hi.loaded.marker.marker.storage
        else {
            panic!("expected MacosHybrid");
        };
        let (_, other_seed) = SoftwareMlDsa65Signer::generate().unwrap();
        blobs
            .put(&ml_dsa_65_keychain_item, "sub-seed", other_seed.as_slice())
            .unwrap();
        let restarted_hybrid = custody_for(
            hybrid_dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );
        let err = restarted_hybrid.load().err().unwrap();
        assert!(
            matches!(
                err,
                CustodyFailure::Problem(ref p)
                    if p.permanent_cause == Some(PermanentLossCause::FingerprintMismatch)
            ),
            "expected hybrid FingerprintMismatch, got {err:?}"
        );
    }

    /// Pre-26 Mac (Secure Enclave P-256 available, ML-DSA confirmed unsupported) automatically
    /// selects Hybrid without software consent, persists across restart, and signs verifiable
    /// RFC 10073 composite proofs.
    #[test]
    fn pre_26_mac_selects_hybrid_persists_across_restart_and_signs() {
        let dir = tempfile::tempdir().unwrap();
        let enclave = Arc::new(SpyFakeEnclave::pre_26_mac());
        let blobs = Arc::new(FakeSecretStore::default());
        let unlocked = Arc::new(AtomicBool::new(true));
        let custody = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );

        let controls = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Unattended,
        };
        let ProbeOutcome::Completed(report) =
            custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("probe must complete");
        };
        assert_eq!(blobs.calls(), 0, "probe must not touch keychain storage");
        let decision = report.evaluate(&controls, &PqIdentityPolicy::default());
        assert!(
            matches!(
                decision,
                SelectionDecision::Ready {
                    target: SelectedTarget::Hybrid,
                    ..
                }
            ),
            "pre-26 Mac must automatically select Hybrid: {decision:?}"
        );

        let prepared = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let verified = custody.verify(prepared).unwrap();
        let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
        assert_eq!(
            installed.loaded.kind(),
            IdentityKind::HybridMlDsa65EcdsaP256Sha512
        );
        // Two items in login keychain: P-256 envelope + ML-DSA-65 seed.
        assert_eq!(blobs.contents().len(), 2);

        let msg = b"hybrid-proof-message";
        let sig = installed.loaded.signer.sign(msg).unwrap();
        installed.loaded.identity().verify(msg, &sig).unwrap();

        // Simulate restart: new IdentityCustody over same dir and login keychain.
        let restarted = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );
        let reloaded = restarted.load().unwrap();
        assert_eq!(reloaded.fingerprint(), installed.loaded.fingerprint());
        let sig2 = reloaded.signer.sign(msg).unwrap();
        reloaded.identity().verify(msg, &sig2).unwrap();
    }

    /// A binary compiled without the macOS 26 SDK reports missing SDK support rather than blaming
    /// the user's macOS version.
    #[test]
    fn missing_macos_26_sdk_reports_build_mismatch_instead_of_os_version() {
        let dir = tempfile::tempdir().unwrap();
        let enclave = Arc::new(SpyFakeEnclave::built_without_macos_26_sdk());
        let blobs = Arc::new(FakeSecretStore::default());
        let unlocked = Arc::new(AtomicBool::new(true));
        let custody = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );

        let controls = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Unattended,
        };
        let ProbeOutcome::Completed(report) =
            custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("probe must complete");
        };
        let explanation = report
            .capabilities
            .unavailable_explanation()
            .expect("missing SDK explanation");
        assert!(
            explanation.contains("compiled without macOS 26 SDK support"),
            "expected missing SDK detail, got: {explanation}"
        );
        assert!(
            !explanation.contains("This version of macOS does not support"),
            "must not blame the running macOS version: {explanation}"
        );
        assert!(
            !explanation.contains(".."),
            "unavailable explanation must not contain double periods: {explanation}"
        );
    }

    /// Mac software ML-DSA-87 stores the 32-byte seed in the login keychain (preserving signed
    /// CLI/helper sharing) and reloads cleanly across restart.
    #[test]
    fn mac_software_ml_dsa_87_persists_in_login_keychain_and_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let enclave = Arc::new(SpyFakeEnclave::default());
        let blobs = Arc::new(FakeSecretStore::default());
        let unlocked = Arc::new(AtomicBool::new(true));
        let custody = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );

        let prepared = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(
                    crate::serving::identity_policy::SoftwareFallbackTier::System,
                ),
                grants_consent: Some(crate::serving::identity_policy::SoftwareFallbackTier::System),
            })
            .unwrap();
        let verified = custody.verify(prepared).unwrap();
        let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
        assert!(matches!(
            installed.loaded.marker.marker.storage,
            StorageReference::MacosKeychain { .. }
        ));
        assert_eq!(blobs.contents().len(), 1);
        assert_eq!(
            enclave.open_call_count(),
            0,
            "software 87 never touches enclave"
        );

        let restarted = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_secs(5),
        );
        let reloaded = restarted.load().unwrap();
        assert_eq!(reloaded.fingerprint(), installed.loaded.fingerprint());
        let sig = reloaded.signer.sign(b"software-msg").unwrap();
        reloaded.identity().verify(b"software-msg", &sig).unwrap();
    }

    /// Lock (keychain or enclave), runtime permanent chip refusal, signing timeout, OS downgrade,
    /// and 10-second probe budget behave strictly per ADR-0116 without data loss or silent descent.
    #[test]
    fn lock_timeout_os_downgrade_and_permanent_refusal_preserve_state() {
        let dir = tempfile::tempdir().unwrap();
        let enclave = Arc::new(SpyFakeEnclave::default());
        let blobs = Arc::new(FakeSecretStore::default());
        let unlocked = Arc::new(AtomicBool::new(true));

        // 1. Locked keychain during probe blocks (never descends to software).
        unlocked.store(false, Ordering::SeqCst);
        let custody = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_millis(80),
        );
        let controls = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Unattended,
        };
        let ProbeOutcome::Completed(report) =
            custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("probe must complete");
        };
        assert!(matches!(
            report.capabilities.hardware_87,
            Some(CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::StoreLocked,
                ..
            })
        ));
        assert!(matches!(
            report.evaluate(&controls, &PqIdentityPolicy::default()),
            SelectionDecision::Remediation(_)
        ));
        unlocked.store(true, Ordering::SeqCst);

        // 2. Create ML-DSA-87 identity.
        let prepared = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::HardwareMlDsa87,
                grants_consent: None,
            })
            .unwrap();
        let verified = custody.verify(prepared).unwrap();
        let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
        let original_fp = installed.loaded.fingerprint();

        // 3. Keychain locked at restart -> FixableUnlock, marker preserved, recovers after unlock.
        blobs.set_available(false);
        let restarted = custody_for(
            dir.path(),
            &enclave,
            &blobs,
            &unlocked,
            Duration::from_millis(80),
        );
        let err = restarted.load().err().unwrap();
        assert!(
            matches!(
                err,
                CustodyFailure::Problem(ref p)
                    if p.disposition == RecoveryDisposition::FixableUnlock
            ),
            "expected FixableUnlock, got {err:?}"
        );
        blobs.set_available(true);

        // 4. OS downgrade losing ML-DSA support on existing identity -> RemediationOnly (OsSupportLost).
        enclave.supports_87.store(false, Ordering::SeqCst);
        let err = restarted.load().err().unwrap();
        assert!(
            matches!(
                err,
                CustodyFailure::Problem(ref p)
                    if p.disposition == RecoveryDisposition::RemediationOnly
                        && p.block_cause == Some(CustodyBlockCause::OsSupportLost)
            ),
            "expected OsSupportLost, got {err:?}"
        );
        enclave.supports_87.store(true, Ordering::SeqCst);

        // 5. Load succeeds again; runtime AuthOrLock is transient and does not invalidate.
        let loaded = restarted.load().unwrap();
        assert_eq!(loaded.fingerprint(), original_fp);
        *enclave.fail_sign.lock().unwrap() = Some(EnclaveErrorKind::AuthOrLock);
        let sign_err = loaded.signer.sign(b"locked").unwrap_err();
        assert!(sign_err.is_transient(), "{sign_err:?}");
        *enclave.fail_sign.lock().unwrap() = None;
        loaded.signer.sign(b"unlocked-again").unwrap();

        // 6. Signing timeout is transient, discards late result, and recovers.
        let (release, gate) = mpsc::channel();
        *enclave.sign_gate.lock().unwrap() = Some(gate);
        let timeout_err = loaded.signer.sign(b"slow").unwrap_err();
        assert!(timeout_err.is_transient(), "{timeout_err:?}");
        release.send(()).unwrap();
        loaded.signer.sign(b"after-timeout").unwrap();

        // 7. Runtime permanent chip refusal immediately invalidates loaded identity while preserving marker.
        *enclave.fail_sign.lock().unwrap() = Some(EnclaveErrorKind::PermanentChipRefusal);
        let perm_err = loaded.signer.sign(b"refused").unwrap_err();
        assert!(perm_err.is_permanent(), "{perm_err:?}");
        let status = restarted.status().unwrap();
        assert!(!status.loaded);
        assert!(matches!(
            status.record,
            IdentityRecordState::Unusable { .. }
        ));
        assert!(
            IdentityMarker::read_file(&dir.path().join("server-identity.json"))
                .unwrap()
                .is_some(),
            "marker preserved until explicit recovery"
        );
        *enclave.fail_sign.lock().unwrap() = None;

        // 8. Probe 10-second total budget with 2s/8s milestones via injectable Clock.
        let clock = Arc::new(SteppingClock {
            step: Duration::from_secs(3),
            elapsed: Mutex::new(Duration::ZERO),
        });
        let unlocked_flag = Arc::clone(&unlocked);
        let backend = Arc::new(MacosIdentityBackend::new(
            Arc::clone(&enclave),
            blobs.clone(),
            Arc::new(move || {
                if unlocked_flag.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("locked").into())
                }
            }),
            HardwareSigning::default(),
        ));
        let timed_custody = IdentityCustody::new(IdentityCustodyConfig {
            data_dir: dir.path().to_path_buf(),
            channel: "test".to_owned(),
            warns_of_software: true,
            backend,
            clock,
            challenges: Arc::new(OsChallengeSource),
            write_file: Arc::new(crate::runtime::replace_private_file),
        });
        let mut stages = Vec::new();
        let ProbeOutcome::Completed(timed_report) = timed_custody.probe(
            &IdentityControls {
                build: IdentityBuildKind::Release,
                strategy: Some(StrategyControl::Hardware),
                software_store: None,
                interaction: InteractionMode::Interactive,
            },
            &ProbeCancellation::new(),
            &mut |progress| {
                stages.push(progress.wait_stage);
            },
        ) else {
            panic!("timed probe returns Completed with timed_out=true");
        };
        assert!(timed_report.timed_out);
        assert!(stages.contains(&ProbeWaitStage::SlowWait));
        assert!(stages.contains(&ProbeWaitStage::ExtendedWait));
        assert!(PROBE_SLOW_NOTICE_AT < PROBE_LONG_WAIT_NOTICE_AT);
    }

    /// Real Mac Secure Enclave integration test (disposable keys in FakeSecretStore, never
    /// touches the user's real login keychain): probes, creates, verifies, installs, reloads
    /// after simulated restart, signs, and independently verifies via `libcrux-ml-dsa` for
    /// hardware ML-DSA-87, hardware ML-DSA-65, hybrid (SE P-256 + ML-DSA-65), and software 87.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "uses this Mac's Secure Enclave"]
    fn secure_enclave_pq_backend_creates_loads_and_verifies_all_macos_strategies() {
        assert!(shaman_macos_enclave::is_available());

        let targets = [
            (SelectedTarget::HardwareMlDsa87, Some(KeyAlgorithm::MlDsa87)),
            (SelectedTarget::HardwareMlDsa65, Some(KeyAlgorithm::MlDsa65)),
            (SelectedTarget::Hybrid, None),
            (
                SelectedTarget::Software(
                    crate::serving::identity_policy::SoftwareFallbackTier::System,
                ),
                None,
            ),
        ];

        for (target, maybe_ml_dsa) in targets {
            if let Some(alg) = maybe_ml_dsa
                && !shaman_macos_enclave::supports_algorithm(alg)
            {
                eprintln!("skipping {target:?}: confirmed unsupported on this macOS version");
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            let blobs = Arc::new(FakeSecretStore::default());
            let make_custody = || {
                let backend = Arc::new(MacosIdentityBackend::new(
                    RealPqEnclave,
                    blobs.clone(),
                    Arc::new(|| Ok(())),
                    HardwareSigning::default(),
                ));
                IdentityCustody::new(IdentityCustodyConfig::new(
                    dir.path().to_path_buf(),
                    "test",
                    true,
                    backend,
                ))
            };

            let custody = make_custody();
            let prepared = match custody.prepare(PrepareRequest {
                target,
                grants_consent: target.software_tier(),
            }) {
                Ok(p) => p,
                Err(CustodyFailure::Problem(p))
                    if p.block_cause == Some(CustodyBlockCause::OsSupportLost) =>
                {
                    eprintln!("skipping {target:?}: confirmed unsupported ({p:?})");
                    continue;
                }
                Err(err) => panic!("unexpected prepare error for {target:?}: {err:?}"),
            };
            let verified = custody.verify(prepared).unwrap();
            let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
            let msg = format!("real-mac-se-message-{target:?}");
            let sig = installed.loaded.signer.sign(msg.as_bytes()).unwrap();
            installed
                .loaded
                .identity()
                .verify(msg.as_bytes(), &sig)
                .expect("CryptoKit signature must verify independently under libcrux-ml-dsa");

            // Simulate restart and reload from disk + FakeSecretStore.
            let restarted = make_custody();
            let reloaded = restarted.load().unwrap();
            assert_eq!(reloaded.fingerprint(), installed.loaded.fingerprint());
            let sig2 = reloaded.signer.sign(msg.as_bytes()).unwrap();
            reloaded
                .identity()
                .verify(msg.as_bytes(), &sig2)
                .expect("reloaded signature must verify");
        }
    }
}
