//! Post-quantum hardware and platform identity custody backends (ADR-0096,
//! ADR-0097, ADR-0115, ADR-0116): Secure Enclave + login keychain on macOS,
//! TPM 2.0 + CNG KSP / DPAPI on Windows, and TPM 2.0 + Secret Service on
//! Linux.

use std::{fmt, sync::Arc};

use serde::{Deserialize, Serialize};

use crate::secret_store::{ItemId, PLATFORM_STORE, SecretStore, Stored};

#[cfg(any(target_os = "macos", test))]
pub(crate) mod macos_pq;
mod signer;
// Windows TPM / CNG backend, tested on every platform over a stand-in.
#[cfg(any(windows, test))]
mod windows;
#[cfg(windows)]
pub(crate) use windows::platform_windows_identity_backend;
// Linux TPM backend, tested on every platform over a stand-in.
#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::platform_linux_identity_backend;

pub(crate) use signer::{HardwareSigning, IDENTITY_SIGN_TIMEOUT};

/// Whether hardware could make or open a key now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HardwareProbe {
    /// It could.
    Available,
    /// The hardware is there, but something its user can put right stands in
    /// the way.
    FixableBlock(HardwareCause),
    /// No hardware this server can use is there.
    Unavailable(HardwareCause),
    /// The hardware did not answer, as said: it may yet, so this is no
    /// reason to keep a key in software instead.
    Transient(String),
}

/// The storage root key a Linux TPM key was wrapped under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) enum LinuxTpmParentSrk {
    /// The persistent SRK at handle `0x81000001`, as the machine's own tools
    /// keep it.
    #[serde(rename = "persistent_0x81000001")]
    Persistent0x81000001,
    /// The ECC P-256 SRK the TCG's template derives under the owner
    /// hierarchy, made afresh for each use.
    #[serde(rename = "transient_owner_ecc_p256")]
    TransientOwnerEccP256,
}

/// Bytes as standard base64, as a marker keeps a TPM's blobs.
pub(crate) mod base64_bytes {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub(crate) fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<u8>, D::Error> {
        STANDARD
            .decode(String::deserialize(deserializer)?)
            .map_err(D::Error::custom)
    }
}

/// The Secure Enclave, as its user knows it.
const SECURE_ENCLAVE: &str = "Secure Enclave";
/// A TPM 2.0, as its user knows it.
#[cfg_attr(not(any(windows, target_os = "linux", test)), allow(dead_code))]
const TPM: &str = "TPM 2.0";

/// What stands in the way of keeping a key in hardware: never read as
/// words, but by kind.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HardwareCause {
    /// This build of Shaman keeps no key in this platform's hardware.
    NoBackend,
    /// The machine has no such hardware, or none the platform offers this
    /// Server, as `detail` says.
    NoHardware(String),
    /// `/dev/tpmrm0` refuses this user (`EACCES`, `EPERM`).
    LinuxTpmPermissionDenied,
    /// The Secure Enclave is there, but the login keychain its key's blob is
    /// kept in is locked, or did not answer.
    MacosKeychainLocked,
    /// The login keychain keeps no item the marker names, as a password
    /// reset renaming it to `login_renamed_1` leaves it.
    MacosKeychainItemMissing,
    /// The Secure Enclave asks for this Mac to be unlocked (`CryptoTokenKit`
    /// `-9`).
    MacosEnclaveAuthLocked,
    /// A Windows network logon, as Win32-OpenSSH's without a password is,
    /// reaches no TPM (`ERROR_NO_SUCH_LOGON_SESSION`).
    WindowsNetworkLogon,
    /// Windows asks to show its user something before using the TPM
    /// (`NTE_SILENT_CONTEXT`).
    WindowsSilentContext,
    /// The TPM has locked itself out after too many failed authorizations.
    TpmLockout,
    /// The TPM stayed busy.
    TpmBusy,
}

impl HardwareCause {
    /// What stands in the way, as its user is told.
    #[cfg_attr(not(any(windows, target_os = "linux", test)), allow(dead_code))]
    pub(crate) fn told(&self) -> String {
        match self {
            Self::NoBackend => "this build of Shaman keeps no keys in this platform's hardware \
                                yet"
            .to_owned(),
            Self::NoHardware(detail) => {
                format!("no {} is available here ({detail})", platform_hardware())
            }
            Self::LinuxTpmPermissionDenied => {
                "this user may not use the TPM at /dev/tpmrm0".to_owned()
            }
            Self::MacosKeychainLocked => "the login keychain the Secure Enclave key is kept in is \
                                          locked"
                .to_owned(),
            Self::MacosKeychainItemMissing => "the login keychain no longer keeps the item the \
                                               Secure Enclave key is kept in"
                .to_owned(),
            Self::MacosEnclaveAuthLocked => {
                "the Secure Enclave asks for this Mac to be unlocked".to_owned()
            }
            Self::WindowsNetworkLogon => {
                "a network logon, as over SSH without a password, cannot use the TPM".to_owned()
            }
            Self::WindowsSilentContext => {
                "Windows asks to show something before it uses the TPM".to_owned()
            }
            Self::TpmLockout => "the TPM has locked itself out after too many failed \
                                 authorizations"
                .to_owned(),
            Self::TpmBusy => "the TPM stayed busy".to_owned(),
        }
    }

    /// What its user can do about it.
    #[cfg_attr(not(any(windows, target_os = "linux", test)), allow(dead_code))]
    pub(crate) fn remediation(&self) -> &'static str {
        match self {
            Self::NoBackend => "Keep this server's identity in software instead.",
            Self::NoHardware(_) => no_hardware_hint(),
            Self::TpmBusy => "Try again shortly.",
            Self::LinuxTpmPermissionDenied => {
                "Run `sudo usermod -aG tss \"$USER\"` to add this user to the tss group, log in \
                 again, and try again. Where /dev/tpmrm0 is 0600 root:root, a udev rule must also \
                 give the tss group access to it."
            }
            Self::MacosKeychainLocked => {
                "Unlock the login keychain, by logging in at this Mac or with `security \
                 unlock-keychain`, and try again."
            }
            Self::MacosKeychainItemMissing => {
                "Restore the item to the login keychain (a password reset can leave the old one \
                 in ~/Library/Keychains as login_renamed_1 or similar), and try again."
            }
            Self::MacosEnclaveAuthLocked => "Unlock this Mac, and try again.",
            Self::WindowsNetworkLogon => {
                "Sign in at this PC, or over SSH with a password, and try again."
            }
            Self::WindowsSilentContext => {
                "Run Shaman from a session that can show a prompt once, and try again."
            }
            Self::TpmLockout => {
                "Wait for the TPM's lockout to end, or clear it from tpm.msc or the firmware \
                 settings, and try again."
            }
        }
    }
}

/// What a user can do about a machine with no hardware to keep a key in.
#[cfg(target_os = "macos")]
#[cfg_attr(not(test), allow(dead_code))]
const NO_HARDWARE_HINT: &str = "A Mac with Apple silicon has a Secure Enclave; an Intel Mac or a \
                                virtual machine has none.";
#[cfg(windows)]
const NO_HARDWARE_HINT: &str = "Turn on TPM 2.0 in the firmware settings, or give this virtual \
                                machine one, and try again.";
#[cfg(any(target_os = "linux", test))]
const LINUX_NO_HARDWARE_HINT: &str = "Turn on TPM 2.0 in the firmware settings, or give this \
                                      virtual machine or container a TPM at /dev/tpmrm0, and try \
                                      again.";
#[cfg(any(target_os = "linux", test))]
const WSL2_NO_HARDWARE_HINT: &str = "WSL2 does not expose a TPM to Linux distros. Keep this \
                                     server's identity in software instead.";
#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
const NO_HARDWARE_HINT: &str = "Shaman keeps keys in hardware only on macOS, Windows and Linux.";

/// The Linux `NoHardware` remediation hint for `in_wsl`: explains that WSL2
/// does not expose a TPM to Linux distros when running inside WSL2, and keeps
/// the firmware / `/dev/tpmrm0` guidance on native Linux.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn linux_no_hardware_hint(in_wsl: bool) -> &'static str {
    if in_wsl {
        WSL2_NO_HARDWARE_HINT
    } else {
        LINUX_NO_HARDWARE_HINT
    }
}

#[cfg_attr(not(any(windows, target_os = "linux", test)), allow(dead_code))]
fn no_hardware_hint() -> &'static str {
    #[cfg(target_os = "linux")]
    {
        linux_no_hardware_hint(crate::pairing::running_in_wsl())
    }
    #[cfg(not(target_os = "linux"))]
    {
        NO_HARDWARE_HINT
    }
}

/// This platform's hardware, as its user knows it.
pub(crate) fn platform_hardware() -> &'static str {
    if cfg!(target_os = "macos") {
        SECURE_ENCLAVE
    } else if cfg!(any(windows, target_os = "linux")) {
        TPM
    } else {
        "hardware"
    }
}

/// Why a key the marker names is gone for good, or the hardware refuses it
/// for good: nothing short of a new identity puts it right.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PermanentLossReason {
    /// The Secure Enclave refuses the key, as one from another Mac
    /// (`CryptoTokenKit` `-3`, `-10`, or `AKSError`).
    MacosChipRefusal,
    /// The TPM refuses the wrapped key, as one from another TPM or one since
    /// cleared (`TPM_RC_INTEGRITY`, `TPM_RC_VALUE`).
    LinuxTpmIntegrity,
    /// The key was wrapped under the persistent SRK `0x81000001`, which is
    /// gone or no longer that key.
    LinuxPersistentSrkMismatch,
    /// The TPM no longer keeps the key (`NTE_BAD_KEYSET`, `NTE_NO_KEY`,
    /// `TPM_20_E_INTEGRITY`).
    WindowsKeyLost,
    /// The marker names hardware of another platform, as a data directory
    /// copied from another machine does.
    PlatformMismatch,
    /// The key opened is not the one the marker records.
    FingerprintMismatch,
}

impl PermanentLossReason {
    /// Why, as its user is told.
    #[cfg_attr(not(any(windows, target_os = "linux", test)), allow(dead_code))]
    pub(crate) fn told(self) -> &'static str {
        match self {
            Self::MacosChipRefusal => {
                "this Mac's Secure Enclave refuses the key, as it refuses one made on another Mac"
            }
            Self::LinuxTpmIntegrity => {
                "this machine's TPM refuses the key, as it refuses one made by another TPM or \
                 before it was cleared"
            }
            Self::LinuxPersistentSrkMismatch => {
                "the TPM storage key at 0x81000001 the key was made under is gone or replaced"
            }
            Self::WindowsKeyLost => "this PC's TPM no longer keeps the key",
            Self::PlatformMismatch => {
                "the key is kept in hardware of another platform, as a data directory copied \
                 from another machine names"
            }
            Self::FingerprintMismatch => "the key the hardware keeps is not this server's",
        }
    }
}

/// Why hardware did not do as it was asked, by kind, so nothing reads its
/// words to tell what to do.
#[cfg_attr(not(any(windows, target_os = "linux", test)), allow(dead_code))]
#[derive(Debug)]
pub(crate) enum HardwareError {
    /// No hardware this Server can use is there.
    Unavailable(HardwareCause),
    /// The hardware is there, but something its user can put right stands in
    /// the way.
    FixableBlock(HardwareCause),
    /// The key is gone for good, or refused for good.
    PermanentRefusal(PermanentLossReason),
    /// It failed as hardware may for a while: it took too long, or its
    /// driver failed.
    Transient(anyhow::Error),
}

impl fmt::Display for HardwareError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(cause) | Self::FixableBlock(cause) => {
                formatter.write_str(&cause.told())
            }
            Self::PermanentRefusal(reason) => formatter.write_str(reason.told()),
            Self::Transient(error) => write!(formatter, "{error:#}"),
        }
    }
}

impl std::error::Error for HardwareError {}

/// The post-quantum [`IdentityBackend`](super::identity_custody::IdentityBackend)
/// of the platform this Server runs on: Secure Enclave + login keychain on
/// macOS, CNG / TPM + DPAPI on Windows, TPM 2.0 + Secret Service on Linux, and
/// software-only elsewhere.
pub(crate) fn platform_identity_backend(
    signing: HardwareSigning,
    store: Arc<dyn SecretStore>,
) -> Arc<dyn super::identity_custody::IdentityBackend> {
    #[cfg(target_os = "macos")]
    {
        let _ = store;
        macos_pq::platform_macos_identity_backend(signing)
    }
    #[cfg(windows)]
    {
        let _ = store;
        platform_windows_identity_backend(signing)
    }
    #[cfg(target_os = "linux")]
    {
        platform_linux_identity_backend(signing, store)
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        let _ = signing;
        Arc::new(SoftwareOnlyIdentityBackend::new(store))
    }
}

/// Software-only post-quantum [`IdentityBackend`](super::identity_custody::IdentityBackend)
/// used for `SHAMAN_IDENTITY_STORE=file` / debug builds / tests and platforms
/// without hardware custody. Never touches platform hardware.
pub(crate) struct SoftwareOnlyIdentityBackend {
    store: Arc<dyn SecretStore>,
}

impl SoftwareOnlyIdentityBackend {
    pub(crate) fn new(store: Arc<dyn SecretStore>) -> Self {
        Self { store }
    }
}

impl super::identity_custody::IdentityBackend for SoftwareOnlyIdentityBackend {
    fn platform_names(&self) -> super::identity_selection::PlatformStorageNames {
        super::identity_selection::PlatformStorageNames::default()
    }

    fn probe_capability(
        &self,
        target: super::identity_selection::ProbeTarget,
        _ctx: &mut super::identity_custody::ProbeStepContext<'_>,
    ) -> super::identity_selection::CapabilityProbeResult {
        use super::identity_selection::{CapabilityProbeResult, ProbeTarget, UnsupportedReason};
        match target {
            ProbeTarget::HardwareMlDsa87 | ProbeTarget::HardwareMlDsa65 | ProbeTarget::Hybrid => {
                CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::NoBackend,
                    detail: "hardware identity custody is not enabled for this backend".to_owned(),
                    remedy: None,
                }
            }
            ProbeTarget::SoftwareSystem => match self.store.get(&ItemId::random()) {
                Ok(_) => CapabilityProbeResult::Available {
                    storage_label: PLATFORM_STORE.to_owned(),
                },
                Err(_) => CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::NoPlatformStore,
                    detail: "platform credential store unavailable".to_owned(),
                    remedy: None,
                },
            },
        }
    }

    fn create(
        &self,
        target: super::identity_custody::BackendCreateTarget,
        label: &str,
    ) -> Result<super::identity_custody::BackendCreatedKey, super::identity_custody::BackendError>
    {
        use super::{
            identity_custody::{BackendCreateTarget, BackendCreatedKey, BackendError},
            identity_marker::StorageReference,
            identity_selection::CustodyBlockCause,
        };
        use shaman_identity::{
            IdentitySigner, ScheduledSigner, SigningSchedulerConfig, SoftwareMlDsa87Signer,
        };

        if target != BackendCreateTarget::SoftwareSystem {
            return Err(BackendError::Unsupported {
                detail: "hardware identity custody is not enabled for this backend".to_owned(),
            });
        }
        let (software, seed) =
            SoftwareMlDsa87Signer::generate().map_err(|err| BackendError::Blocked {
                cause: CustodyBlockCause::Transient,
                detail: err.to_string(),
                remediation: "Retry identity creation.".to_owned(),
            })?;
        let item = ItemId::random();
        self.store
            .put(&item, label, &*seed)
            .map_err(|err| BackendError::Blocked {
                cause: CustodyBlockCause::Transient,
                detail: format!(
                    "could not store software identity key in {PLATFORM_STORE}: {err:#}"
                ),
                remediation: "Check the platform credential store or allow the file tier."
                    .to_owned(),
            })?;
        let signer = IdentitySigner::new(ScheduledSigner::new_software(
            software,
            SigningSchedulerConfig::default(),
        ));
        let storage = {
            #[cfg(target_os = "macos")]
            {
                StorageReference::MacosKeychain { item }
            }
            #[cfg(windows)]
            {
                StorageReference::WindowsSoftwareKsp { item }
            }
            #[cfg(not(any(target_os = "macos", windows)))]
            {
                StorageReference::LinuxSecretService { item }
            }
        };
        Ok(BackendCreatedKey { storage, signer })
    }

    fn open(
        &self,
        kind: shaman_identity::IdentityKind,
        storage: &super::identity_marker::StorageReference,
    ) -> Result<shaman_identity::IdentitySigner, super::identity_custody::BackendError> {
        use super::{
            identity_custody::{BackendError, PermanentLossCause},
            identity_marker::StorageReference,
            identity_selection::CustodyBlockCause,
        };
        use shaman_identity::{
            IdentityKind, IdentitySigner, ML_DSA_SEED_LEN, ScheduledSigner, SigningSchedulerConfig,
            SoftwareMlDsa87Signer,
        };

        if kind != IdentityKind::SoftwareMlDsa87 {
            return Err(BackendError::Unsupported {
                detail: format!("software-only backend cannot open {kind:?}"),
            });
        }
        let item = match storage {
            StorageReference::MacosKeychain { item }
            | StorageReference::WindowsSoftwareKsp { item }
            | StorageReference::LinuxSecretService { item } => item,
            _ => {
                return Err(BackendError::Unsupported {
                    detail: "software-only backend only opens system-store software keys"
                        .to_owned(),
                });
            }
        };
        match self.store.get(item) {
            Ok(Stored::Found(bytes)) => {
                let seed: [u8; ML_DSA_SEED_LEN] =
                    bytes
                        .as_slice()
                        .try_into()
                        .map_err(|_| BackendError::Permanent {
                            cause: PermanentLossCause::CorruptMaterial,
                            detail: "stored ML-DSA-87 seed has unexpected length".to_owned(),
                        })?;
                let software = SoftwareMlDsa87Signer::from_seed(&seed);
                Ok(IdentitySigner::new(ScheduledSigner::new_software(
                    software,
                    SigningSchedulerConfig::default(),
                )))
            }
            Ok(Stored::NoSuchItem) => Err(BackendError::Permanent {
                cause: PermanentLossCause::KeyErased,
                detail: format!("identity key item was deleted from {PLATFORM_STORE}"),
            }),
            Err(err) => Err(BackendError::Blocked {
                cause: CustodyBlockCause::StoreLocked,
                detail: format!(
                    "the platform credential store ({PLATFORM_STORE}) did not answer: {err:#}; \
                     no new key was made"
                ),
                remediation: "Unlock the platform credential store and retry.".to_owned(),
            }),
        }
    }

    fn delete_external(
        &self,
        storage: &super::identity_marker::StorageReference,
    ) -> Result<(), super::identity_custody::BackendError> {
        use super::identity_marker::StorageReference;
        if let StorageReference::MacosKeychain { item }
        | StorageReference::WindowsSoftwareKsp { item }
        | StorageReference::LinuxSecretService { item } = storage
        {
            let _ = self.store.delete(item);
        }
        Ok(())
    }
}

/// Best-effort deleter for retired pre-cutover legacy external keys (ADR-0117).
/// Intentionally has no open or sign capability.
pub(crate) struct PlatformLegacyExternalKeyDeleter {
    store: Arc<dyn SecretStore>,
}

impl PlatformLegacyExternalKeyDeleter {
    pub(crate) fn for_this_machine(store: Arc<dyn SecretStore>) -> Self {
        Self { store }
    }
}

impl super::legacy_migration::LegacyExternalKeyDeleter for PlatformLegacyExternalKeyDeleter {
    fn delete_legacy_key(
        &self,
        key_ref: super::legacy_migration::LegacyExternalKeyRef,
    ) -> anyhow::Result<()> {
        use super::legacy_migration::LegacyExternalKeyRef;
        match key_ref {
            LegacyExternalKeyRef::SystemStore { item }
            | LegacyExternalKeyRef::MacosSecureEnclave { item } => {
                self.store.delete(&item)?;
                Ok(())
            }
            LegacyExternalKeyRef::WindowsTpm { item } => {
                #[cfg(windows)]
                {
                    windows::delete_legacy_windows_tpm_key(&item)
                        .map_err(|err| anyhow::anyhow!("{err}"))
                }
                #[cfg(not(windows))]
                {
                    let _ = item;
                    Ok(())
                }
            }
        }
    }
}

/// Asserts that `said` capitalises no domain term, as text its user reads
/// never does.
#[cfg(test)]
pub(crate) fn assert_lowercase_domain_terms(said: &str) {
    for term in [
        "Server", "Pairing", "Relay", "Login", "Peer", "Remote", "Invite", "Notice",
    ] {
        assert!(
            !said
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| word == term || word.strip_suffix('s') == Some(term)),
            "{term} is capitalised in: {said}"
        );
    }
}

/// Deterministic in-memory post-quantum [`IdentityBackend`] for unit tests of
/// `IdentityKey`, `IdentityAdmin`, and `ServingController`.
#[cfg(test)]
pub(crate) struct FakePqBackend {
    state: std::sync::Mutex<FakePqState>,
    store: Option<Arc<dyn SecretStore>>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FakePqCalls {
    pub(crate) probes: usize,
}

#[cfg(test)]
struct FakePqState {
    probe: HardwareProbe,
    hardware_65_probe: Option<super::identity_selection::CapabilityProbeResult>,
    hybrid_probe: Option<super::identity_selection::CapabilityProbeResult>,
    keys: std::collections::HashMap<ItemId, [u8; shaman_identity::ML_DSA_SEED_LEN]>,
    hybrid_keys: std::collections::HashMap<ItemId, shaman_identity::IdentitySigner>,
    fail_open: Option<fn() -> HardwareError>,
    refuse_signing_after: Option<usize>,
    calls: FakePqCalls,
}

#[cfg(test)]
impl FakePqBackend {
    pub(crate) fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(FakePqState {
                probe: HardwareProbe::Available,
                hardware_65_probe: None,
                hybrid_probe: None,
                keys: std::collections::HashMap::new(),
                hybrid_keys: std::collections::HashMap::new(),
                fail_open: None,
                refuse_signing_after: None,
                calls: FakePqCalls::default(),
            }),
            store: None,
        }
    }

    pub(crate) fn with_store(mut self, store: Arc<dyn SecretStore>) -> Self {
        self.store = Some(store);
        self
    }

    pub(crate) fn set_probe(&self, probe: HardwareProbe) {
        self.state.lock().unwrap().probe = probe;
    }

    pub(crate) fn set_hardware_65_probe(
        &self,
        probe: Option<super::identity_selection::CapabilityProbeResult>,
    ) {
        self.state.lock().unwrap().hardware_65_probe = probe;
    }

    pub(crate) fn set_hybrid_probe(
        &self,
        probe: Option<super::identity_selection::CapabilityProbeResult>,
    ) {
        self.state.lock().unwrap().hybrid_probe = probe;
    }

    pub(crate) fn fail_open(&self, failure: Option<fn() -> HardwareError>) {
        self.state.lock().unwrap().fail_open = failure;
    }

    pub(crate) fn refuse_signing_after(&self, remaining: Option<usize>) {
        self.state.lock().unwrap().refuse_signing_after = remaining;
    }

    pub(crate) fn key_count(&self) -> usize {
        self.state.lock().unwrap().keys.len()
    }

    pub(crate) fn calls(&self) -> FakePqCalls {
        self.state.lock().unwrap().calls
    }

    fn make_signer(
        &self,
        seed: [u8; shaman_identity::ML_DSA_SEED_LEN],
    ) -> shaman_identity::IdentitySigner {
        use shaman_identity::{
            AttemptGuard, CanonicalIdentity, HardwareSigningJob, IdentitySigner, JobFailure,
            ScheduledSigner, SigningSchedulerConfig, SoftwareMlDsa87Signer,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct FakeHardwareJob {
            software: SoftwareMlDsa87Signer,
            refuse_after: Option<usize>,
            signed: AtomicUsize,
        }

        impl HardwareSigningJob for FakeHardwareJob {
            fn sign_attempt(
                &mut self,
                message: &[u8],
                guard: &AttemptGuard,
            ) -> Result<Vec<u8>, JobFailure> {
                guard.check()?;
                let n = self.signed.fetch_add(1, Ordering::SeqCst);
                if self.refuse_after.is_some_and(|limit| n >= limit) {
                    return Err(JobFailure::Permanent(
                        "fake hardware refused key permanently".to_owned(),
                    ));
                }
                self.software
                    .sign_pure(message)
                    .map(|sig| sig.to_vec())
                    .map_err(JobFailure::from)
            }

            fn reopen(&mut self) -> Result<(), JobFailure> {
                Ok(())
            }
        }

        let software = SoftwareMlDsa87Signer::from_seed(&seed);
        let identity = CanonicalIdentity::hardware_ml_dsa_87(software.public_key_bytes());
        let refuse_after = self.state.lock().unwrap().refuse_signing_after;
        let job = FakeHardwareJob {
            software,
            refuse_after,
            signed: AtomicUsize::new(0),
        };
        let scheduled = ScheduledSigner::try_spawn_hardware(
            move || Ok((identity, job)),
            SigningSchedulerConfig::default(),
            |err| err,
        )
        .expect("spawn fake PQ hardware signer");
        IdentitySigner::new(scheduled)
    }
}

#[cfg(test)]
impl super::identity_custody::IdentityBackend for FakePqBackend {
    fn platform_names(&self) -> super::identity_selection::PlatformStorageNames {
        super::identity_selection::PlatformStorageNames::default()
    }

    fn is_supported_storage_platform(
        &self,
        storage: &super::identity_marker::StorageReference,
    ) -> bool {
        matches!(
            storage,
            super::identity_marker::StorageReference::MacosSecureEnclave { .. }
                | super::identity_marker::StorageReference::MacosHybrid { .. }
                | super::identity_marker::StorageReference::SoftwareFile { .. }
        )
    }

    fn probe_capability(
        &self,
        target: super::identity_selection::ProbeTarget,
        _ctx: &mut super::identity_custody::ProbeStepContext<'_>,
    ) -> super::identity_selection::CapabilityProbeResult {
        use super::identity_selection::{
            CapabilityProbeResult, CustodyBlockCause, ProbeTarget, UnsupportedReason,
        };
        match target {
            ProbeTarget::HardwareMlDsa87 => {
                let mut state = self.state.lock().unwrap();
                state.calls.probes += 1;
                match &state.probe {
                    HardwareProbe::Available => CapabilityProbeResult::Available {
                        storage_label: platform_hardware().to_owned(),
                    },
                    HardwareProbe::FixableBlock(cause) => {
                        let mapped = match cause {
                            HardwareCause::LinuxTpmPermissionDenied => {
                                CustodyBlockCause::PermissionDenied
                            }
                            HardwareCause::MacosKeychainLocked
                            | HardwareCause::MacosKeychainItemMissing
                            | HardwareCause::MacosEnclaveAuthLocked => {
                                CustodyBlockCause::StoreLocked
                            }
                            HardwareCause::TpmLockout => CustodyBlockCause::TpmLockout,
                            HardwareCause::WindowsNetworkLogon => CustodyBlockCause::NetworkLogon,
                            HardwareCause::WindowsSilentContext
                            | HardwareCause::NoBackend
                            | HardwareCause::NoHardware(_) => CustodyBlockCause::Transient,
                            HardwareCause::TpmBusy => CustodyBlockCause::Busy,
                        };
                        CapabilityProbeResult::Blocked {
                            cause: mapped,
                            detail: cause.told(),
                            remediation: cause.remediation().to_owned(),
                        }
                    }
                    HardwareProbe::Unavailable(cause) => {
                        let (reason, detail) = match cause {
                            HardwareCause::NoHardware(detail) => {
                                (UnsupportedReason::NoHardware, detail.clone())
                            }
                            cause => (UnsupportedReason::NoBackend, cause.told()),
                        };
                        CapabilityProbeResult::ConfirmedUnsupported {
                            reason,
                            detail,
                            remedy: Some(cause.remediation().to_owned()),
                        }
                    }
                    HardwareProbe::Transient(detail) => CapabilityProbeResult::Blocked {
                        cause: CustodyBlockCause::Transient,
                        detail: detail.clone(),
                        remediation: "Try again shortly.".to_owned(),
                    },
                }
            }
            ProbeTarget::HardwareMlDsa65 => self
                .state
                .lock()
                .unwrap()
                .hardware_65_probe
                .clone()
                .unwrap_or_else(|| CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::NoBackend,
                    detail: "not configured on fake backend".to_owned(),
                    remedy: None,
                }),
            ProbeTarget::Hybrid => self
                .state
                .lock()
                .unwrap()
                .hybrid_probe
                .clone()
                .unwrap_or_else(|| CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::NoBackend,
                    detail: "not configured on fake backend".to_owned(),
                    remedy: None,
                }),
            ProbeTarget::SoftwareSystem => {
                if let Some(store) = &self.store {
                    match store.get(&ItemId::random()) {
                        Ok(_) => CapabilityProbeResult::Available {
                            storage_label: PLATFORM_STORE.to_owned(),
                        },
                        Err(_) => CapabilityProbeResult::ConfirmedUnsupported {
                            reason: UnsupportedReason::NoPlatformStore,
                            detail: "platform credential store unavailable".to_owned(),
                            remedy: None,
                        },
                    }
                } else {
                    CapabilityProbeResult::ConfirmedUnsupported {
                        reason: UnsupportedReason::NoPlatformStore,
                        detail: "no platform credential store configured on fake backend"
                            .to_owned(),
                        remedy: None,
                    }
                }
            }
        }
    }

    fn create(
        &self,
        target: super::identity_custody::BackendCreateTarget,
        _label: &str,
    ) -> Result<super::identity_custody::BackendCreatedKey, super::identity_custody::BackendError>
    {
        use super::{
            identity_custody::{BackendCreateTarget, BackendCreatedKey, BackendError},
            identity_marker::StorageReference,
        };
        use ring::{
            rand::SystemRandom,
            signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair as _},
        };
        use shaman_identity::{
            CompositeSigner, IdentitySigner, P256PublicKey, SignError, SoftwareMlDsa65Signer,
            generate_ml_dsa_seed,
        };

        match target {
            BackendCreateTarget::HardwareMlDsa87 => {
                let seed = generate_ml_dsa_seed().expect("generate ML-DSA seed");
                let item = ItemId::random();
                self.state.lock().unwrap().keys.insert(item, *seed);
                let signer = self.make_signer(*seed);
                let checksum = blake3::hash(seed.as_slice()).to_hex().to_string();
                Ok(BackendCreatedKey {
                    storage: StorageReference::MacosSecureEnclave {
                        item,
                        envelope_checksum: checksum,
                    },
                    signer,
                })
            }
            BackendCreateTarget::Hybrid => {
                let (mldsa65, _) = SoftwareMlDsa65Signer::generate().expect("generate ML-DSA-65");
                let rng = SystemRandom::new();
                let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
                    .expect("generate P-256");
                let p256 = Arc::new(
                    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                        .expect("load P-256"),
                );
                let pub_key =
                    P256PublicKey::from_uncompressed(p256.public_key().as_ref()).expect("p256 pub");
                let signer =
                    IdentitySigner::new(CompositeSigner::new(mldsa65, pub_key, move |m_prime| {
                        let rng = SystemRandom::new();
                        p256.sign(&rng, m_prime)
                            .map(|sig| sig.as_ref().to_vec())
                            .map_err(|_| SignError::permanent("fake hybrid p256 failed"))
                    }));
                let p256_enclave_item = ItemId::random();
                let ml_dsa_65_keychain_item = ItemId::random();
                let checksum = blake3::hash(pkcs8.as_ref()).to_hex().to_string();
                self.state
                    .lock()
                    .unwrap()
                    .hybrid_keys
                    .insert(p256_enclave_item, signer.clone());
                Ok(BackendCreatedKey {
                    storage: StorageReference::MacosHybrid {
                        p256_enclave_item,
                        p256_envelope_checksum: checksum,
                        ml_dsa_65_keychain_item,
                    },
                    signer,
                })
            }
            other => Err(BackendError::Unsupported {
                detail: format!("fake backend does not create {other:?}"),
            }),
        }
    }

    fn open(
        &self,
        _kind: shaman_identity::IdentityKind,
        storage: &super::identity_marker::StorageReference,
    ) -> Result<shaman_identity::IdentitySigner, super::identity_custody::BackendError> {
        use super::{
            identity_custody::{BackendError, PermanentLossCause},
            identity_marker::StorageReference,
            identity_selection::CustodyBlockCause,
        };

        let fail_open = self.state.lock().unwrap().fail_open;
        if let Some(failure) = fail_open {
            return Err(match failure() {
                HardwareError::PermanentRefusal(reason) => BackendError::Permanent {
                    cause: PermanentLossCause::HardwareRefusal,
                    detail: reason.told().to_owned(),
                },
                HardwareError::FixableBlock(cause) => BackendError::Blocked {
                    cause: CustodyBlockCause::Transient,
                    detail: cause.told(),
                    remediation: cause.remediation().to_owned(),
                },
                HardwareError::Unavailable(cause) => BackendError::Unsupported {
                    detail: cause.told(),
                },
                HardwareError::Transient(err) => BackendError::Blocked {
                    cause: CustodyBlockCause::Transient,
                    detail: err.to_string(),
                    remediation: "Try again shortly.".to_owned(),
                },
            });
        }
        match storage {
            StorageReference::MacosSecureEnclave { item, .. } => {
                let seed = self
                    .state
                    .lock()
                    .unwrap()
                    .keys
                    .get(item)
                    .copied()
                    .ok_or_else(|| BackendError::Permanent {
                        cause: PermanentLossCause::KeyErased,
                        detail: "fake hardware no longer keeps the key".to_owned(),
                    })?;
                Ok(self.make_signer(seed))
            }
            StorageReference::MacosHybrid {
                p256_enclave_item, ..
            } => self
                .state
                .lock()
                .unwrap()
                .hybrid_keys
                .get(p256_enclave_item)
                .cloned()
                .ok_or_else(|| BackendError::Permanent {
                    cause: PermanentLossCause::KeyErased,
                    detail: "fake hybrid key no longer exists".to_owned(),
                }),
            _ => Err(BackendError::Permanent {
                cause: PermanentLossCause::PlatformMismatch,
                detail: "storage reference is not for fake hardware".to_owned(),
            }),
        }
    }

    fn delete_external(
        &self,
        storage: &super::identity_marker::StorageReference,
    ) -> Result<(), super::identity_custody::BackendError> {
        use super::identity_marker::StorageReference;
        match storage {
            StorageReference::MacosSecureEnclave { item, .. } => {
                self.state.lock().unwrap().keys.remove(item);
            }
            StorageReference::MacosHybrid {
                p256_enclave_item, ..
            } => {
                self.state
                    .lock()
                    .unwrap()
                    .hybrid_keys
                    .remove(p256_enclave_item);
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever stands in the way of keeping a key in hardware, its user is
    /// told what and what to do about it, in plain words: an operator
    /// fixing a TPM's permissions is told the exact command first.
    #[test]
    fn every_cause_is_told_with_what_to_do_about_it() {
        let causes = [
            HardwareCause::NoBackend,
            HardwareCause::NoHardware("detail".to_owned()),
            HardwareCause::LinuxTpmPermissionDenied,
            HardwareCause::MacosKeychainLocked,
            HardwareCause::MacosKeychainItemMissing,
            HardwareCause::MacosEnclaveAuthLocked,
            HardwareCause::WindowsNetworkLogon,
            HardwareCause::WindowsSilentContext,
            HardwareCause::TpmLockout,
            HardwareCause::TpmBusy,
        ];
        for cause in &causes {
            let (told, remediation) = (cause.told(), cause.remediation());
            assert!(!told.is_empty() && !remediation.is_empty(), "{cause:?}");
            assert!(remediation.ends_with('.'), "{cause:?}: {remediation}");
            for said in [told.as_str(), remediation] {
                assert_lowercase_domain_terms(said);
            }
        }
        assert!(
            HardwareCause::LinuxTpmPermissionDenied
                .remediation()
                .starts_with("Run `sudo usermod -aG tss \"$USER\"`")
        );
        assert!(
            HardwareCause::MacosKeychainLocked
                .remediation()
                .contains("security unlock-keychain")
        );
        let native_hint = linux_no_hardware_hint(false);
        assert!(native_hint.contains("firmware settings"), "{native_hint}");
        assert!(native_hint.contains("/dev/tpmrm0"), "{native_hint}");
        assert!(!native_hint.contains("WSL2"), "{native_hint}");
        assert_lowercase_domain_terms(native_hint);

        let wsl_hint = linux_no_hardware_hint(true);
        assert!(
            wsl_hint.contains("WSL2 does not expose a TPM to Linux distros"),
            "{wsl_hint}"
        );
        assert!(!wsl_hint.contains("firmware settings"), "{wsl_hint}");
        assert!(wsl_hint.ends_with('.'), "{wsl_hint}");
        assert_lowercase_domain_terms(wsl_hint);
        for reason in [
            PermanentLossReason::MacosChipRefusal,
            PermanentLossReason::LinuxTpmIntegrity,
            PermanentLossReason::LinuxPersistentSrkMismatch,
            PermanentLossReason::WindowsKeyLost,
            PermanentLossReason::PlatformMismatch,
            PermanentLossReason::FingerprintMismatch,
        ] {
            assert_eq!(
                HardwareError::PermanentRefusal(reason).to_string(),
                reason.told()
            );
            assert_lowercase_domain_terms(reason.told());
        }
    }

    #[test]
    fn software_only_backend_creates_native_platform_storage_reference_and_reopens() {
        use super::super::identity_custody::{BackendCreateTarget, IdentityBackend as _};
        use crate::secret_store::FakeSecretStore;

        let store = Arc::new(FakeSecretStore::default());
        let backend = SoftwareOnlyIdentityBackend::new(store);
        let created = backend
            .create(BackendCreateTarget::SoftwareSystem, "test-label")
            .expect("create software system identity");
        assert!(
            created.storage.is_native_platform(),
            "created storage reference must be native on this platform: {:?}",
            created.storage
        );
        let reopened = backend
            .open(
                shaman_identity::IdentityKind::SoftwareMlDsa87,
                &created.storage,
            )
            .expect("reopen software system identity");
        assert_eq!(reopened.fingerprint(), created.signer.fingerprint());
        backend
            .delete_external(&created.storage)
            .expect("delete software system identity");
    }
}
