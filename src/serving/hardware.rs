//! Hardware a server's identity key can be kept in, where it cannot be
//! read out or copied to another machine (ADR-0096, ADR-0097): the Secure
//! Enclave on macOS, and a TPM 2.0 on Windows and Linux. A
//! [`HardwareKeyStore`] makes, opens and deletes such keys, answering each
//! with an [`IdentitySigner`] whose key's private bytes never enter this
//! process, and a [`HardwareKeyRef`] — what the Server's marker records to
//! open it again.

#[cfg(test)]
use std::{collections::HashMap, sync::Mutex};
use std::{fmt, sync::Arc, time::Duration};

#[cfg(test)]
use anyhow::anyhow;
use serde::{Deserialize, Serialize};

use crate::secret_store::{BoundedCalls, ItemId};
use crate::signer::IdentitySigner;

// The Secure Enclave's store is tested on every platform, over a stand-in
// for the chip.
#[cfg(any(target_os = "macos", test))]
mod macos;
#[cfg(any(target_os = "macos", test))]
pub(crate) mod macos_pq;
mod signer;
// So is a TPM's, over a stand-in for CNG.
#[cfg(any(windows, test))]
mod windows;
#[cfg(windows)]
#[allow(unused_imports)] // Staged behind internal interfaces until cutover (#1146).
pub(crate) use windows::platform_windows_identity_backend;
// And a Linux TPM's, over a stand-in for the TPM.
#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(target_os = "linux")]
#[allow(unused_imports)] // Staged behind internal interfaces until cutover (#1146).
pub(crate) use linux::platform_linux_identity_backend;

#[cfg(test)]
pub(crate) use signer::{HandleFailure, HardwareSigner, SigningHandle};
pub(crate) use signer::{HardwareSigning, IDENTITY_SIGN_TIMEOUT};

/// Hardware that keeps P-256 keys it never gives up, signing with them on
/// request.
pub(crate) trait HardwareKeyStore: Send + Sync {
    /// The hardware, as its user knows it: "Secure Enclave", "TPM 2.0".
    fn backend_name(&self) -> &'static str;

    /// Whether a key could be made or opened now: a light check, which
    /// changes nothing and shows its user nothing.
    fn probe(&self) -> HardwareProbe;

    /// Makes a new key, which never leaves the hardware, labelled `label`
    /// wherever the platform shows its user what it keeps: what the marker
    /// records of it, and what signs with it.
    fn create(&self, label: &str) -> Result<(HardwareKeyRef, IdentitySigner), HardwareError>;

    /// What signs with the key `key_ref` names.
    fn open(&self, key_ref: &HardwareKeyRef) -> Result<IdentitySigner, HardwareError>;

    /// Deletes the key `key_ref` names, where the platform keeps anything of
    /// it outside the marker.
    fn delete(&self, key_ref: &HardwareKeyRef) -> Result<(), HardwareError>;
}

/// Whether hardware could make or open a key now.
#[cfg_attr(
    not(any(test, target_os = "macos", windows, target_os = "linux")),
    expect(
        dead_code,
        reason = "Shaman keeps no key in any other platform's hardware"
    )
)]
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

/// What the marker records of a key kept in hardware, to open it again.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kept_in", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum HardwareKeyRef {
    /// In this Mac's Secure Enclave, the key's opaque blob kept in the login
    /// keychain as the item `item`.
    MacosSecureEnclave { item: ItemId },
    /// In this PC's TPM, as the CurrentUser CNG key named for `item`.
    WindowsTpm { item: ItemId },
    /// Wrapped by this machine's TPM under `parent_srk`, as the blobs
    /// `TPM2_Create` answered, which only that TPM can load.
    LinuxTpm {
        parent_srk: LinuxTpmParentSrk,
        #[serde(with = "base64_bytes")]
        private_blob: Vec<u8>,
        #[serde(with = "base64_bytes")]
        public_blob: Vec<u8>,
    },
}

impl HardwareKeyRef {
    /// Whether the hardware it names is of the platform this Server runs on.
    pub(crate) fn native_here(&self) -> bool {
        match self {
            Self::MacosSecureEnclave { .. } => cfg!(target_os = "macos"),
            Self::WindowsTpm { .. } => cfg!(windows),
            Self::LinuxTpm { .. } => cfg!(target_os = "linux"),
        }
    }

    /// The hardware it names, as its user knows it.
    pub(crate) fn backend_name(&self) -> &'static str {
        match self {
            Self::MacosSecureEnclave { .. } => SECURE_ENCLAVE,
            Self::WindowsTpm { .. } | Self::LinuxTpm { .. } => TPM,
        }
    }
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
const TPM: &str = "TPM 2.0";

/// What stands in the way of keeping a key in hardware: never read as
/// words, but by kind.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "each platform's backend gives only its own hardware's causes"
    )
)]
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
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "each platform's backend gives only its own hardware's reasons"
    )
)]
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

/// The hardware of the platform this Server runs on: the Secure Enclave on
/// macOS, and the TPM 2.0 on Windows and Linux. No other platform's is kept
/// in, so there it counts as unavailable, a key its marker names there
/// included.
pub(crate) fn platform_hardware_key_store(signing: HardwareSigning) -> Arc<dyn HardwareKeyStore> {
    #[cfg(target_os = "macos")]
    return macos::platform_secure_enclave(signing);
    #[cfg(windows)]
    return windows::platform_windows_tpm(signing);
    #[cfg(target_os = "linux")]
    return linux::platform_linux_tpm(signing);
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        let _ = signing;
        Arc::new(NoHardwareKeyStore)
    }
}

/// Hardware a Server does not use: none is available, and a key its marker
/// names in another platform's hardware is refused for good.
pub(crate) struct NoHardwareKeyStore;

impl NoHardwareKeyStore {
    /// Why `key_ref` cannot be reached.
    fn unreachable(key_ref: &HardwareKeyRef) -> HardwareError {
        if key_ref.native_here() {
            HardwareError::Unavailable(HardwareCause::NoBackend)
        } else {
            HardwareError::PermanentRefusal(PermanentLossReason::PlatformMismatch)
        }
    }
}

impl HardwareKeyStore for NoHardwareKeyStore {
    fn backend_name(&self) -> &'static str {
        platform_hardware()
    }

    fn probe(&self) -> HardwareProbe {
        HardwareProbe::Unavailable(HardwareCause::NoBackend)
    }

    fn create(&self, _label: &str) -> Result<(HardwareKeyRef, IdentitySigner), HardwareError> {
        Err(HardwareError::Unavailable(HardwareCause::NoBackend))
    }

    fn open(&self, key_ref: &HardwareKeyRef) -> Result<IdentitySigner, HardwareError> {
        Err(Self::unreachable(key_ref))
    }

    fn delete(&self, key_ref: &HardwareKeyRef) -> Result<(), HardwareError> {
        Err(Self::unreachable(key_ref))
    }
}

/// Hardware each call to which is given up on once it has taken longer than
/// its timeout, as [`BoundedCalls`] gives calls up, so a wedged TPM driver or
/// TPM Base Services holds up neither a Server's start nor `/serve`. A probe
/// given up on finds the hardware not answering, and any other call fails
/// transiently; a key made by a call given up on is deleted once made, as no
/// marker will name it.
pub(crate) struct BoundedHardwareStore {
    store: Arc<dyn HardwareKeyStore>,
    calls: BoundedCalls,
}

impl BoundedHardwareStore {
    /// `store`, each call to which is given up on after `timeout`.
    pub(crate) fn new(store: Arc<dyn HardwareKeyStore>, timeout: Duration) -> Self {
        Self {
            store,
            calls: BoundedCalls::new(timeout),
        }
    }

    /// What `call` answers of the store, as [`BoundedCalls::call`] answers.
    fn call<T: Send + 'static>(
        &self,
        call: impl FnOnce(&dyn HardwareKeyStore) -> Result<T, HardwareError> + Send + 'static,
        abandoned: impl FnOnce(&dyn HardwareKeyStore, Result<T, HardwareError>) + Send + 'static,
    ) -> Result<T, HardwareError> {
        self.calls
            .call(
                &self.store,
                "shaman-hardware-key-store",
                move |store| call(store),
                move |store, answered| abandoned(store, answered),
            )
            .map_err(HardwareError::Transient)?
    }
}

impl HardwareKeyStore for BoundedHardwareStore {
    fn backend_name(&self) -> &'static str {
        self.store.backend_name()
    }

    fn probe(&self) -> HardwareProbe {
        self.calls
            .call(
                &self.store,
                "shaman-hardware-key-store",
                |store| store.probe(),
                |_, _| {},
            )
            .unwrap_or_else(|unanswered| HardwareProbe::Transient(format!("{unanswered:#}")))
    }

    fn create(&self, label: &str) -> Result<(HardwareKeyRef, IdentitySigner), HardwareError> {
        let label = label.to_owned();
        self.call(
            move |store| store.create(&label),
            |store, made| {
                if let Ok((key_ref, signer)) = made {
                    // Its handle closed first, so the platform deletes it
                    // whole.
                    drop(signer);
                    match store.delete(&key_ref) {
                        Ok(()) => tracing::info!(
                            "a hardware-backed key made after its use was given up on is deleted"
                        ),
                        Err(left) => tracing::warn!(
                            "a hardware-backed key made after its use was given up on is left in \
                             {}: {left:#}",
                            store.backend_name()
                        ),
                    }
                }
            },
        )
    }

    fn open(&self, key_ref: &HardwareKeyRef) -> Result<IdentitySigner, HardwareError> {
        let key_ref = key_ref.clone();
        self.call(move |store| store.open(&key_ref), |_, _| {})
    }

    fn delete(&self, key_ref: &HardwareKeyRef) -> Result<(), HardwareError> {
        let key_ref = key_ref.clone();
        self.call(move |store| store.delete(&key_ref), |_, _| {})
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

/// How a [`FakeHardwareKeyStore`] fails a call: a new error each time it is
/// asked.
#[cfg(test)]
pub(crate) type FakeFailure = fn() -> HardwareError;

/// Hardware held in memory for tests, its keys software keys signing
/// through a real [`HardwareSigner`], which can be made to answer as
/// hardware that is missing, blocked, refusing or slow would.
#[cfg(test)]
pub(crate) struct FakeHardwareKeyStore {
    /// The kind of key it makes, as its key refs name it.
    makes: FakeKind,
    signing: HardwareSigning,
    state: Arc<Mutex<FakeHardware>>,
    /// What the next call waits on, where it is to wait.
    stalled: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

/// Which platform's key refs a [`FakeHardwareKeyStore`] makes.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum FakeKind {
    MacosSecureEnclave,
    WindowsTpm,
    LinuxTpm,
}

#[cfg(test)]
#[derive(Default)]
struct FakeHardware {
    probe: Option<HardwareProbe>,
    failing_create: Option<FakeFailure>,
    failing_open: Option<FakeFailure>,
    failing_delete: Option<FakeFailure>,
    /// How many more signatures each key opened or made from now on makes
    /// before it refuses for good.
    refusing_after: Option<usize>,
    keys: HashMap<ItemId, Vec<u8>>,
    /// How many handles are open on each key, held by a signer's thread.
    open_handles: HashMap<ItemId, usize>,
    /// How many deletes came while a handle was open on the key.
    deleted_while_open: usize,
    calls: FakeCalls,
}

/// How many of each call a [`FakeHardwareKeyStore`] has been asked.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FakeCalls {
    pub(crate) probes: usize,
    pub(crate) creates: usize,
    pub(crate) opens: usize,
    pub(crate) deletes: usize,
}

#[cfg(test)]
impl FakeHardwareKeyStore {
    /// Hardware that makes keys of the kind `makes`, and is available.
    pub(crate) fn new(makes: FakeKind) -> Self {
        Self {
            makes,
            signing: HardwareSigning {
                sign_timeout: Duration::from_secs(10),
                busy_backoff: Duration::from_millis(1),
            },
            state: Arc::default(),
            stalled: Mutex::default(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FakeHardware> {
        self.state.lock().expect("fake hardware is not poisoned")
    }

    /// Makes every probe answer `probe`, and every create fail to match
    /// where it is not `Available`.
    pub(crate) fn set_probe(&self, probe: HardwareProbe) {
        self.state().probe = Some(probe);
    }

    /// Fails every create with what `failure` makes, until given `None`.
    pub(crate) fn fail_create(&self, failure: Option<FakeFailure>) {
        self.state().failing_create = failure;
    }

    /// Fails every open with what `failure` makes, until given `None`.
    pub(crate) fn fail_open(&self, failure: Option<FakeFailure>) {
        self.state().failing_open = failure;
    }

    /// Fails every delete with what `failure` makes, until given `None`.
    pub(crate) fn fail_delete(&self, failure: Option<FakeFailure>) {
        self.state().failing_delete = failure;
    }

    /// Has each key made or opened from now on sign `signatures` times and
    /// then refuse for good, as a chip whose TPM was cleared does: none at
    /// all, as a Secure Enclave refuses a blob of another Mac's at its first
    /// signature.
    pub(crate) fn refuse_signing_after(&self, signatures: Option<usize>) {
        self.state().refusing_after = signatures;
    }

    /// Leaves the next call unanswered until what this answers is dropped.
    pub(crate) fn stall_next(&self) -> std::sync::mpsc::Sender<()> {
        let (released, release) = std::sync::mpsc::channel();
        *self.stalled.lock().unwrap() = Some(release);
        released
    }

    /// How many of each call it has been asked.
    pub(crate) fn calls(&self) -> FakeCalls {
        self.state().calls
    }

    /// How many probes, creates, opens and deletes it has been asked, all
    /// told: none, for a server that never touched its hardware.
    pub(crate) fn touched(&self) -> usize {
        let calls = self.calls();
        calls.probes + calls.creates + calls.opens + calls.deletes
    }

    /// How many deletes came while a handle was open on the key, as a
    /// platform may refuse, or half carry out: none, where each key is
    /// deleted only once what signed with it is dropped.
    pub(crate) fn deleted_while_open(&self) -> usize {
        self.state().deleted_while_open
    }

    /// How many keys it keeps.
    pub(crate) fn key_count(&self) -> usize {
        self.state().keys.len()
    }

    /// Forgets every key it keeps, as a cleared TPM does.
    pub(crate) fn clear(&self) {
        self.state().keys.clear();
    }

    /// Waits out a stall set up for the next call.
    fn answering(&self) {
        let stalled = self.stalled.lock().unwrap().take();
        if let Some(stalled) = stalled {
            let _ = stalled.recv();
        }
    }

    /// The item a key ref of this fake names.
    fn item_of(key_ref: &HardwareKeyRef) -> Option<ItemId> {
        match key_ref {
            HardwareKeyRef::MacosSecureEnclave { item } | HardwareKeyRef::WindowsTpm { item } => {
                Some(*item)
            }
            HardwareKeyRef::LinuxTpm { private_blob, .. } => {
                serde_json::from_slice(private_blob).ok()
            }
        }
    }

    /// What signs with the PKCS#8 key `key`.
    fn signer(
        &self,
        item: ItemId,
        key: Vec<u8>,
        refusing_after: Option<usize>,
    ) -> Result<IdentitySigner, HardwareError> {
        let state = Arc::clone(&self.state);
        let signer = HardwareSigner::spawn(
            move || {
                let key = crate::signer::SoftwareSigner::from_pkcs8(&key)
                    .map_err(HardwareError::Transient)?;
                let public_key = crate::signer::Signer::public_key(&key);
                *state.lock().unwrap().open_handles.entry(item).or_default() += 1;
                Ok((
                    public_key,
                    FakeHandle {
                        key,
                        refusing_after,
                        item,
                        state,
                    },
                ))
            },
            self.signing,
        )?;
        IdentitySigner::new(signer).map_err(HardwareError::Transient)
    }
}

/// A fake hardware key's handle, on its signing thread.
#[cfg(test)]
struct FakeHandle {
    key: crate::signer::SoftwareSigner,
    refusing_after: Option<usize>,
    item: ItemId,
    state: Arc<Mutex<FakeHardware>>,
}

#[cfg(test)]
impl Drop for FakeHandle {
    fn drop(&mut self) {
        if let Some(open) = self.state.lock().unwrap().open_handles.get_mut(&self.item) {
            *open -= 1;
        }
    }
}

#[cfg(test)]
impl SigningHandle for FakeHandle {
    fn sign(&mut self, message: &[u8]) -> Result<Vec<u8>, HandleFailure> {
        match self.refusing_after.as_mut() {
            Some(0) => {
                return Err(HandleFailure::Failed(HardwareError::PermanentRefusal(
                    PermanentLossReason::LinuxTpmIntegrity,
                )));
            }
            Some(left) => *left -= 1,
            None => {}
        }
        crate::signer::Signer::sign(&self.key, message)
            .map_err(|error| HandleFailure::Failed(HardwareError::Transient(error)))
    }

    fn reopen(&mut self) -> Result<(), HardwareError> {
        Ok(())
    }
}

#[cfg(test)]
impl HardwareKeyStore for FakeHardwareKeyStore {
    fn backend_name(&self) -> &'static str {
        match self.makes {
            FakeKind::MacosSecureEnclave => SECURE_ENCLAVE,
            FakeKind::WindowsTpm | FakeKind::LinuxTpm => TPM,
        }
    }

    fn probe(&self) -> HardwareProbe {
        self.answering();
        let mut state = self.state();
        state.calls.probes += 1;
        state.probe.clone().unwrap_or(HardwareProbe::Available)
    }

    fn create(&self, _label: &str) -> Result<(HardwareKeyRef, IdentitySigner), HardwareError> {
        self.answering();
        let (key, refusing_after, item) = {
            let mut state = self.state();
            state.calls.creates += 1;
            if let Some(failure) = state.failing_create {
                return Err(failure());
            }
            match state.probe.clone() {
                Some(HardwareProbe::FixableBlock(cause)) => {
                    return Err(HardwareError::FixableBlock(cause));
                }
                Some(HardwareProbe::Unavailable(cause)) => {
                    return Err(HardwareError::Unavailable(cause));
                }
                Some(HardwareProbe::Transient(detail)) => {
                    return Err(HardwareError::Transient(anyhow!(detail)));
                }
                Some(HardwareProbe::Available) | None => {}
            }
            let key = rcgen::KeyPair::generate()
                .map_err(|error| HardwareError::Transient(anyhow!(error)))?
                .serialize_der();
            let item = ItemId::random();
            state.keys.insert(item, key.clone());
            (key, state.refusing_after, item)
        };
        let key_ref = match self.makes {
            FakeKind::MacosSecureEnclave => HardwareKeyRef::MacosSecureEnclave { item },
            FakeKind::WindowsTpm => HardwareKeyRef::WindowsTpm { item },
            FakeKind::LinuxTpm => HardwareKeyRef::LinuxTpm {
                parent_srk: LinuxTpmParentSrk::TransientOwnerEccP256,
                private_blob: serde_json::to_vec(&item).expect("an item encodes"),
                public_blob: b"fake public".to_vec(),
            },
        };
        Ok((key_ref, self.signer(item, key, refusing_after)?))
    }

    fn open(&self, key_ref: &HardwareKeyRef) -> Result<IdentitySigner, HardwareError> {
        self.answering();
        let (item, key, refusing_after) = {
            let mut state = self.state();
            state.calls.opens += 1;
            if let Some(failure) = state.failing_open {
                return Err(failure());
            }
            let kept = Self::item_of(key_ref)
                .and_then(|item| Some((item, state.keys.get(&item).cloned()?)));
            let Some((item, key)) = kept else {
                return Err(match key_ref {
                    HardwareKeyRef::MacosSecureEnclave { .. } => {
                        HardwareError::FixableBlock(HardwareCause::MacosKeychainItemMissing)
                    }
                    HardwareKeyRef::WindowsTpm { .. } => {
                        HardwareError::PermanentRefusal(PermanentLossReason::WindowsKeyLost)
                    }
                    HardwareKeyRef::LinuxTpm { .. } => {
                        HardwareError::PermanentRefusal(PermanentLossReason::LinuxTpmIntegrity)
                    }
                });
            };
            (item, key, state.refusing_after)
        };
        self.signer(item, key, refusing_after)
    }

    fn delete(&self, key_ref: &HardwareKeyRef) -> Result<(), HardwareError> {
        self.answering();
        let mut state = self.state();
        state.calls.deletes += 1;
        if let Some(failure) = state.failing_delete {
            return Err(failure());
        }
        if let Some(item) = Self::item_of(key_ref) {
            if state.open_handles.get(&item).is_some_and(|open| *open > 0) {
                state.deleted_while_open += 1;
                return Err(HardwareError::Transient(anyhow!(
                    "a handle is open on the key still"
                )));
            }
            state.keys.remove(&item);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Each hardware key ref is kept flat, by the hardware that keeps it,
    /// a Linux TPM's blobs as base64; a ref of any other shape, or with a
    /// field more, is refused.
    #[test]
    fn hardware_key_refs_are_kept_flat_and_strictly() {
        let item = ItemId::random();
        for (key_ref, kept) in [
            (
                HardwareKeyRef::MacosSecureEnclave { item },
                json!({ "kept_in": "macos_secure_enclave", "item": item.to_string() }),
            ),
            (
                HardwareKeyRef::WindowsTpm { item },
                json!({ "kept_in": "windows_tpm", "item": item.to_string() }),
            ),
            (
                HardwareKeyRef::LinuxTpm {
                    parent_srk: LinuxTpmParentSrk::Persistent0x81000001,
                    private_blob: vec![0, 1, 2, 250],
                    public_blob: b"public".to_vec(),
                },
                json!({
                    "kept_in": "linux_tpm",
                    "parent_srk": "persistent_0x81000001",
                    "private_blob": "AAEC+g==",
                    "public_blob": "cHVibGlj",
                }),
            ),
        ] {
            assert_eq!(serde_json::to_value(&key_ref).unwrap(), kept);
            assert_eq!(
                serde_json::from_value::<HardwareKeyRef>(kept.clone()).unwrap(),
                key_ref
            );
            let mut more = kept;
            more["later"] = json!(true);
            assert!(serde_json::from_value::<HardwareKeyRef>(more).is_err());
        }
        assert_eq!(
            serde_json::to_value(LinuxTpmParentSrk::TransientOwnerEccP256).unwrap(),
            json!("transient_owner_ecc_p256")
        );
    }

    /// With no hardware kept in, none is available, and a key ref naming
    /// another platform's hardware is refused for good, as one of this
    /// platform's is not.
    #[test]
    fn no_hardware_is_unavailable_and_refuses_another_platforms_keys_for_good() {
        let store = NoHardwareKeyStore;
        assert_eq!(
            store.probe(),
            HardwareProbe::Unavailable(HardwareCause::NoBackend)
        );
        assert!(matches!(
            store.create("label"),
            Err(HardwareError::Unavailable(HardwareCause::NoBackend))
        ));
        let item = ItemId::random();
        for key_ref in [
            HardwareKeyRef::MacosSecureEnclave { item },
            HardwareKeyRef::WindowsTpm { item },
            HardwareKeyRef::LinuxTpm {
                parent_srk: LinuxTpmParentSrk::TransientOwnerEccP256,
                private_blob: vec![1],
                public_blob: vec![2],
            },
        ] {
            let opened = store.open(&key_ref).err().unwrap();
            if key_ref.native_here() {
                assert!(matches!(
                    opened,
                    HardwareError::Unavailable(HardwareCause::NoBackend)
                ));
            } else {
                assert!(matches!(
                    opened,
                    HardwareError::PermanentRefusal(PermanentLossReason::PlatformMismatch)
                ));
            }
        }
    }

    /// Bounded hardware answers as the hardware it bounds does, while that
    /// answers in time.
    #[test]
    fn bounded_hardware_answers_as_its_hardware_does() {
        let fake = Arc::new(FakeHardwareKeyStore::new(FakeKind::WindowsTpm));
        let store = BoundedHardwareStore::new(fake.clone(), Duration::from_secs(10));
        assert_eq!(store.backend_name(), "TPM 2.0");
        assert_eq!(store.probe(), HardwareProbe::Available);
        let (key_ref, signer) = store.create("label").unwrap();
        signer.sign(b"message").unwrap();
        let opened = store.open(&key_ref).unwrap();
        assert_eq!(opened.public_key(), signer.public_key());
        assert!(
            store.delete(&key_ref).is_err(),
            "the fake refuses to delete a key a handle is open on"
        );
        drop((signer, opened));
        store.delete(&key_ref).unwrap();
        assert_eq!(fake.deleted_while_open(), 1);
        assert!(matches!(
            store.open(&key_ref),
            Err(HardwareError::PermanentRefusal(
                PermanentLossReason::WindowsKeyLost
            ))
        ));
        fake.set_probe(HardwareProbe::FixableBlock(HardwareCause::TpmLockout));
        assert_eq!(
            store.probe(),
            HardwareProbe::FixableBlock(HardwareCause::TpmLockout)
        );

        fake.fail_create(Some(|| {
            HardwareError::FixableBlock(HardwareCause::WindowsNetworkLogon)
        }));
        assert!(matches!(
            store.create("label"),
            Err(HardwareError::FixableBlock(
                HardwareCause::WindowsNetworkLogon
            ))
        ));
        fake.fail_delete(Some(|| {
            HardwareError::PermanentRefusal(PermanentLossReason::WindowsKeyLost)
        }));
        assert!(matches!(
            store.delete(&key_ref),
            Err(HardwareError::PermanentRefusal(
                PermanentLossReason::WindowsKeyLost
            ))
        ));
    }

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

    /// Hardware that does not answer in time is given up on: a probe, and
    /// anything else, fails transiently. A key it makes
    /// once its create has been given up on is deleted, as no marker will
    /// name it.
    #[test]
    fn hardware_that_does_not_answer_in_time_is_given_up_on() {
        let fake = Arc::new(FakeHardwareKeyStore::new(FakeKind::MacosSecureEnclave));
        let store = BoundedHardwareStore::new(fake.clone(), Duration::from_millis(20));

        let stalled = fake.stall_next();
        let HardwareProbe::Transient(detail) = store.probe() else {
            panic!("a probe given up on fails transiently");
        };
        assert_eq!(detail, "it did not answer within 20ms");
        drop(stalled);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while fake.calls().probes == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the probe given up on is answered"
            );
            std::thread::sleep(Duration::from_millis(1));
        }

        let stalled = fake.stall_next();
        let Err(HardwareError::Transient(error)) = store.create("label") else {
            panic!("a create given up on fails transiently");
        };
        assert_eq!(error.to_string(), "it did not answer within 20ms");
        drop(stalled);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while fake.calls().deletes == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the key made is deleted"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(fake.key_count(), 0);
        assert_eq!(
            fake.deleted_while_open(),
            0,
            "the key is deleted once its handle is closed"
        );
    }
}
