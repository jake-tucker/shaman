//! This PC's TPM 2.0, as a Server keeps its identity key in it (ADR-0096,
//! ADR-0097): the key is made by the Microsoft Platform Crypto Provider, a
//! CNG key storage provider over the TPM, and never leaves the chip. Each
//! is a key of the user the Server runs as, made without elevation, named
//! `ai.shaman.server-identity/` and the item its marker names, and kept by
//! Windows under `%LOCALAPPDATA%\Microsoft\Crypto\PCPKSP`. Nothing asked of
//! CNG may show its user anything, as an unattended Server, started at
//! login by a Scheduled Task, can show nobody.
//!
//! CNG is reached through `windows-sys` on Windows alone; everywhere else an
//! [`NCrypt`] stands in for it, so what the store asks of CNG, how it holds
//! CNG's handles, and what it makes of CNG's answers are tested on every
//! platform.

use std::fmt;
#[cfg(windows)]
use std::sync::Arc;

use anyhow::{anyhow, bail};
use shaman_identity::{
    AttemptGuard, COMPOSITE_LABEL, CanonicalIdentity, HardwareSigningJob, IdentityKind,
    IdentitySigner as PqIdentitySigner, JobFailure, ML_DSA_65_PUBLIC_KEY_LEN,
    ML_DSA_65_SIGNATURE_LEN, ML_DSA_87_PUBLIC_KEY_LEN, ML_DSA_87_SIGNATURE_LEN, ML_DSA_SEED_LEN,
    P256PublicKey, ScheduledSigner, SigningSchedulerConfig, SoftwareMlDsa65Signer,
    SoftwareMlDsa87Signer, composite_message_representative, generate_ml_dsa_seed,
};
use subtle::ConstantTimeEq as _;
use zeroize::Zeroizing;

use super::{
    HardwareCause, HardwareError, HardwareKeyRef, HardwareKeyStore, HardwareProbe, HardwareSigning,
    PermanentLossReason, TPM,
    signer::{HandleFailure, HardwareSigner, SigningHandle},
};
use crate::{
    secret_store::ItemId,
    serving::{
        identity_custody::{
            BackendCreateTarget, BackendCreatedKey, BackendError, IdentityBackend,
            PermanentLossCause, ProbeStepContext, ProbeStepTick,
        },
        identity_marker::{StorageReference, WindowsSoftwareRef},
        identity_selection::{
            CapabilityProbeResult, CustodyBlockCause, PlatformStorageNames, ProbeTarget,
            UnsupportedReason,
        },
        p256_der::{ecdsa_der_from_rs, p256_spki_from_xy},
    },
    signer::IdentitySigner,
};

/// What a CNG call answers: `ERROR_SUCCESS`, or why it failed, as an
/// `HRESULT`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct SecurityStatus(pub(crate) i32);

impl SecurityStatus {
    /// The status whose `HRESULT` reads as `code`.
    const fn of(code: u32) -> Self {
        Self(code.cast_signed())
    }

    /// The name Windows gives it, where it is one this store acts on.
    fn name(self) -> Option<&'static str> {
        NAMED
            .iter()
            .find(|(status, _)| *status == self)
            .map(|(_, name)| *name)
    }
}

impl fmt::Display for SecurityStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let code = self.0.cast_unsigned();
        match self.name() {
            Some(name) => write!(formatter, "{name} ({code:#010X})"),
            None => write!(formatter, "{code:#010X}"),
        }
    }
}

impl fmt::Debug for SecurityStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

/// The TPM is not ready, or not there: what a PC with no TPM 2.0 answers.
const NTE_DEVICE_NOT_READY: SecurityStatus = SecurityStatus::of(0x8009_0030);
/// The provider cannot do as asked: what a TPM 1.2 answers of P-256 keys.
const NTE_NOT_SUPPORTED: SecurityStatus = SecurityStatus::of(0x8009_0029);
/// TPM Base Services finds no TPM.
const TBS_E_TPM_NOT_FOUND: SecurityStatus = SecurityStatus::of(0x8028_400F);
/// No key goes by the name asked for.
const NTE_BAD_KEYSET: SecurityStatus = SecurityStatus::of(0x8009_0016);
/// The key asked for does not exist.
const NTE_NO_KEY: SecurityStatus = SecurityStatus::of(0x8009_000D);
/// The TPM refuses the key's blob, as one cleared since it was made.
const TPM_20_E_INTEGRITY: SecurityStatus = SecurityStatus::of(0x8028_009F);
/// The logon session has no credentials to reach the TPM with, as a network
/// logon has not: `HRESULT_FROM_WIN32(ERROR_NO_SUCH_LOGON_SESSION)`.
const ERROR_NO_SUCH_LOGON_SESSION: SecurityStatus = SecurityStatus::of(0x8007_0520);
/// The provider would have to show its user something, and was told not
/// to.
const NTE_SILENT_CONTEXT: SecurityStatus = SecurityStatus::of(0x8009_0022);
/// The TPM has locked itself out after too many failed authorizations.
const TPM_20_E_LOCKOUT: SecurityStatus = SecurityStatus::of(0x8028_0921);
/// The handle no longer reaches its object, as after the machine slept.
const NTE_INVALID_HANDLE: SecurityStatus = SecurityStatus::of(0x8009_0026);
/// TPM Base Services no longer knows the context, as after it restarted.
const TBS_E_INVALID_CONTEXT: SecurityStatus = SecurityStatus::of(0x8028_4004);
/// TPM Base Services is not running, as while it restarts.
const TBS_E_SERVICE_NOT_RUNNING: SecurityStatus = SecurityStatus::of(0x8028_4008);
/// The TPM asks to be asked again (`TPM_RC_RETRY`).
const TPM_20_E_RETRY: SecurityStatus = SecurityStatus::of(0x8028_0922);
/// The TPM is testing itself (`TPM_RC_TESTING`).
const TPM_20_E_TESTING: SecurityStatus = SecurityStatus::of(0x8028_090A);
/// The TPM has no room for the object now (`TPM_RC_OBJECT_MEMORY`).
const TPM_20_E_OBJECT_MEMORY: SecurityStatus = SecurityStatus::of(0x8028_0902);
/// The call takes none of the flags it was given.
const NTE_BAD_FLAGS: SecurityStatus = SecurityStatus::of(0x8009_0009);
/// The algorithm identifier is not known to this provider.
const NTE_BAD_ALGID: SecurityStatus = SecurityStatus::of(0x8009_0008);
/// Stored key material or data failed cryptographic validation.
const NTE_BAD_DATA: SecurityStatus = SecurityStatus::of(0x8009_0005);
/// The key handle or stored key material is damaged.
const NTE_BAD_KEY: SecurityStatus = SecurityStatus::of(0x8009_0003);
/// The key is not in a valid state for the requested operation.
const NTE_BAD_KEY_STATE: SecurityStatus = SecurityStatus::of(0x8009_000B);
/// The requested export blob type does not match this key's algorithm.
const NTE_BAD_TYPE: SecurityStatus = SecurityStatus::of(0x8009_000A);
/// Access to the provider or key was denied (`NTE_PERM`).
const NTE_PERM: SecurityStatus = SecurityStatus::of(0x8009_0010);
/// A parameter passed to CNG was invalid.
const NTE_INVALID_PARAMETER: SecurityStatus = SecurityStatus::of(0x8009_0027);
/// Access was denied (`E_ACCESSDENIED`).
const E_ACCESSDENIED: SecurityStatus = SecurityStatus::of(0x8007_0005);

/// Each status this store acts on, by the name Windows gives it.
const NAMED: [(SecurityStatus, &str); 24] = [
    (NTE_DEVICE_NOT_READY, "NTE_DEVICE_NOT_READY"),
    (NTE_NOT_SUPPORTED, "NTE_NOT_SUPPORTED"),
    (TBS_E_TPM_NOT_FOUND, "TBS_E_TPM_NOT_FOUND"),
    (NTE_BAD_KEYSET, "NTE_BAD_KEYSET"),
    (NTE_NO_KEY, "NTE_NO_KEY"),
    (TPM_20_E_INTEGRITY, "TPM_20_E_INTEGRITY"),
    (ERROR_NO_SUCH_LOGON_SESSION, "ERROR_NO_SUCH_LOGON_SESSION"),
    (NTE_SILENT_CONTEXT, "NTE_SILENT_CONTEXT"),
    (TPM_20_E_LOCKOUT, "TPM_20_E_LOCKOUT"),
    (NTE_INVALID_HANDLE, "NTE_INVALID_HANDLE"),
    (TBS_E_INVALID_CONTEXT, "TBS_E_INVALID_CONTEXT"),
    (TBS_E_SERVICE_NOT_RUNNING, "TBS_E_SERVICE_NOT_RUNNING"),
    (TPM_20_E_RETRY, "TPM_20_E_RETRY"),
    (TPM_20_E_TESTING, "TPM_20_E_TESTING"),
    (TPM_20_E_OBJECT_MEMORY, "TPM_20_E_OBJECT_MEMORY"),
    (NTE_BAD_FLAGS, "NTE_BAD_FLAGS"),
    (NTE_BAD_ALGID, "NTE_BAD_ALGID"),
    (NTE_BAD_DATA, "NTE_BAD_DATA"),
    (NTE_BAD_KEY, "NTE_BAD_KEY"),
    (NTE_BAD_KEY_STATE, "NTE_BAD_KEY_STATE"),
    (NTE_BAD_TYPE, "NTE_BAD_TYPE"),
    (NTE_PERM, "NTE_PERM"),
    (NTE_INVALID_PARAMETER, "NTE_INVALID_PARAMETER"),
    (E_ACCESSDENIED, "E_ACCESSDENIED"),
];

// The statuses above are Windows's own.
#[cfg(windows)]
const _: () = {
    use windows_sys::Win32::Foundation as F;
    assert!(NTE_DEVICE_NOT_READY.0 == F::NTE_DEVICE_NOT_READY);
    assert!(NTE_NOT_SUPPORTED.0 == F::NTE_NOT_SUPPORTED);
    assert!(TBS_E_TPM_NOT_FOUND.0 == F::TBS_E_TPM_NOT_FOUND);
    assert!(NTE_BAD_KEYSET.0 == F::NTE_BAD_KEYSET);
    assert!(NTE_NO_KEY.0 == F::NTE_NO_KEY);
    assert!(TPM_20_E_INTEGRITY.0 == F::TPM_20_E_INTEGRITY);
    assert!(
        ERROR_NO_SUCH_LOGON_SESSION.0.cast_unsigned()
            == 0x8007_0000 | F::ERROR_NO_SUCH_LOGON_SESSION
    );
    assert!(NTE_SILENT_CONTEXT.0 == F::NTE_SILENT_CONTEXT);
    assert!(TPM_20_E_LOCKOUT.0 == F::TPM_20_E_LOCKOUT);
    assert!(NTE_INVALID_HANDLE.0 == F::NTE_INVALID_HANDLE);
    assert!(TBS_E_INVALID_CONTEXT.0 == F::TBS_E_INVALID_CONTEXT);
    assert!(TBS_E_SERVICE_NOT_RUNNING.0 == F::TBS_E_SERVICE_NOT_RUNNING);
    assert!(TPM_20_E_RETRY.0 == F::TPM_20_E_RETRY);
    assert!(TPM_20_E_TESTING.0 == F::TPM_20_E_TESTING);
    assert!(TPM_20_E_OBJECT_MEMORY.0 == F::TPM_20_E_OBJECT_MEMORY);
    assert!(NTE_BAD_FLAGS.0 == F::NTE_BAD_FLAGS);
    assert!(NTE_BAD_ALGID.0 == F::NTE_BAD_ALGID);
    assert!(NTE_BAD_DATA.0 == F::NTE_BAD_DATA);
    assert!(NTE_BAD_KEY.0 == F::NTE_BAD_KEY);
    assert!(NTE_BAD_KEY_STATE.0 == F::NTE_BAD_KEY_STATE);
    assert!(NTE_BAD_TYPE.0 == F::NTE_BAD_TYPE);
    assert!(NTE_PERM.0 == F::NTE_PERM);
    assert!(NTE_INVALID_PARAMETER.0 == F::NTE_INVALID_PARAMETER);
    assert!(E_ACCESSDENIED.0 == F::E_ACCESSDENIED);
};

/// What a CNG handle is: a provider's, a key's, or any object's.
pub(crate) type RawHandle = usize;

/// Asks the provider not to show its user anything, as an unattended Server
/// never can: passed to every call that could, so to every call but
/// `NCryptIsAlgSupported`, which shows nothing and takes no flags, and
/// `NCryptCreatePersistedKey` where the provider refuses it there (see
/// [`ProviderHandle::create_key`]).
const NCRYPT_SILENT_FLAG: u32 = 0x40;
/// Makes a key for the machine rather than for the user: never passed, so
/// every key is the CurrentUser's, made without elevation.
#[cfg(any(windows, test))]
const NCRYPT_MACHINE_KEY_FLAG: u32 = 0x20;
/// Replaces a key of the same name: never passed, so no key is ever lost to
/// another made under its name.
#[cfg(any(windows, test))]
const NCRYPT_OVERWRITE_KEY_FLAG: u32 = 0x80;
/// Persists a property alongside the key in CNG key storage (`NCRYPT_PERSIST_FLAG`).
const NCRYPT_PERSIST_FLAG: u32 = 0x8000_0000;
/// Passes `BCRYPT_PQDSA_PADDING_INFO` to `NCryptSignHash` for PQDSA context /
/// prehash parameters (`NCRYPT_PAD_PQDSA_FLAG` / `BCRYPT_PAD_PQDSA`).
#[cfg(any(windows, test))]
const NCRYPT_PAD_PQDSA_FLAG: u32 = 0x20;
/// Export policy flag allowing private key export (`NCRYPT_ALLOW_EXPORT_FLAG`):
/// never set, so every Software KSP key is non-exportable.
#[cfg(any(windows, test))]
const NCRYPT_ALLOW_EXPORT_FLAG: u32 = 0x01;
/// Forbids DPAPI from displaying any UI prompt (`CRYPTPROTECT_UI_FORBIDDEN`).
#[cfg(windows)]
const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x01;

#[cfg(windows)]
const _: () = {
    use windows_sys::Win32::Security::Cryptography as C;
    assert!(NCRYPT_SILENT_FLAG == C::NCRYPT_SILENT_FLAG);
    assert!(NCRYPT_MACHINE_KEY_FLAG == C::NCRYPT_MACHINE_KEY_FLAG);
    assert!(NCRYPT_OVERWRITE_KEY_FLAG == C::NCRYPT_OVERWRITE_KEY_FLAG);
    assert!(NCRYPT_PERSIST_FLAG == C::NCRYPT_PERSIST_FLAG);
    assert!(NCRYPT_ALLOW_EXPORT_FLAG == C::NCRYPT_ALLOW_EXPORT_FLAG);
    assert!(CRYPTPROTECT_UI_FORBIDDEN == C::CRYPTPROTECT_UI_FORBIDDEN);
};

/// A NUL-terminated UTF-16 string, as CNG reads names: never holding a NUL
/// before its end.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Wide(Vec<u16>);

impl Wide {
    /// `text`, NUL-terminated, which holds no NUL of its own.
    fn new(text: &str) -> Self {
        debug_assert!(!text.contains('\0'), "{text:?} holds a NUL");
        Self(text.encode_utf16().chain([0]).collect())
    }

    /// Where CNG reads it from, for as long as it is borrowed.
    #[cfg(windows)]
    fn as_ptr(&self) -> *const u16 {
        self.0.as_ptr()
    }

    /// Little-endian UTF-16 bytes including the trailing NUL, as
    /// `NCryptSetProperty` takes wide-string property values.
    #[cfg_attr(not(test), allow(dead_code))]
    fn as_le_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.0.len() * 2);
        for unit in &self.0 {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    /// The text, without its NUL.
    #[cfg(test)]
    fn text(&self) -> String {
        String::from_utf16(&self.0[..self.0.len() - 1]).expect("it was made from text")
    }
}

/// CNG's key storage functions, each as its Windows function does, safe to
/// call: a handle passed is one the same `NCrypt` answered and has not yet
/// freed, and a buffer is a slice CNG writes no further than. On Windows
/// it is `ncrypt.dll`; elsewhere a stand-in, so what this store asks of CNG,
/// and makes of its answers, is tested on every platform.
pub(crate) trait NCrypt: Send + Sync + 'static {
    /// `NCryptOpenStorageProvider`: a handle to the provider `provider`.
    fn open_storage_provider(&self, provider: &Wide) -> Result<RawHandle, SecurityStatus>;

    /// `NCryptIsAlgSupported`: whether `provider` makes keys of `algorithm`.
    fn is_alg_supported(
        &self,
        provider: RawHandle,
        algorithm: &Wide,
        flags: u32,
    ) -> Result<(), SecurityStatus>;

    /// `NCryptCreatePersistedKey`: a handle to a new key of `algorithm`
    /// named `name` (or an ephemeral, non-persisted key when `name` is `None`),
    /// which the provider makes usable once finalized.
    fn create_persisted_key(
        &self,
        provider: RawHandle,
        algorithm: &Wide,
        name: Option<&Wide>,
        flags: u32,
    ) -> Result<RawHandle, SecurityStatus>;

    /// `NCryptSetProperty`: sets `property` on `object` to `value`.
    fn set_property(
        &self,
        object: RawHandle,
        property: &Wide,
        value: &[u8],
        flags: u32,
    ) -> Result<(), SecurityStatus>;

    /// `NCryptFinalizeKey`: makes and keeps the key `key` is a handle to.
    fn finalize_key(&self, key: RawHandle, flags: u32) -> Result<(), SecurityStatus>;

    /// `NCryptOpenKey`: a handle to the key `provider` keeps as `name`.
    fn open_key(
        &self,
        provider: RawHandle,
        name: &Wide,
        flags: u32,
    ) -> Result<RawHandle, SecurityStatus>;

    /// `NCryptExportKey`: writes the key's blob of type `blob_type` into
    /// `output`, answering how many bytes it wrote; given no `output`,
    /// answers how many it would.
    fn export_key(
        &self,
        key: RawHandle,
        blob_type: &Wide,
        output: Option<&mut [u8]>,
        flags: u32,
    ) -> Result<usize, SecurityStatus>;

    /// `NCryptSignHash`: writes the key's signature of `digest` into
    /// `signature`, answering how many bytes it wrote.
    fn sign_hash(
        &self,
        key: RawHandle,
        digest: &[u8],
        signature: &mut [u8],
        flags: u32,
    ) -> Result<usize, SecurityStatus>;

    /// `NCryptSignHash` for pure ML-DSA over `message` with optional FIPS 204
    /// `context` (passed via `BCRYPT_PQDSA_PADDING_INFO` with
    /// `NCRYPT_PAD_PQDSA_FLAG` when non-empty).
    fn sign_pqdsa(
        &self,
        key: RawHandle,
        message: &[u8],
        context: &[u8],
        signature: &mut [u8],
        flags: u32,
    ) -> Result<usize, SecurityStatus>;

    /// `NCryptDeleteKey`: deletes the key, and frees `key` with it where it
    /// succeeds; where it fails, `key` is open still.
    fn delete_key(&self, key: RawHandle, flags: u32) -> Result<(), SecurityStatus>;

    /// `NCryptFreeObject`: frees `handle`.
    fn free_object(&self, handle: RawHandle) -> Result<(), SecurityStatus>;
}

/// An open CNG handle, freed once dropped.
struct Handle<N: NCrypt> {
    raw: RawHandle,
    ncrypt: &'static N,
}

impl<N: NCrypt> Drop for Handle<N> {
    fn drop(&mut self) {
        if let Err(status) = self.ncrypt.free_object(self.raw) {
            // A handle that no longer reaches its object, as after the
            // machine slept, may be freed and refuse it.
            tracing::debug!("CNG did not free a handle: {status}");
        }
    }
}

/// An open handle to a key storage provider.
struct ProviderHandle<N: NCrypt>(Handle<N>);

impl<N: NCrypt> ProviderHandle<N> {
    /// The Platform Crypto Provider, as `ncrypt` reaches it.
    fn open(ncrypt: &'static N) -> Result<Self, SecurityStatus> {
        Self::open_named(ncrypt, PLATFORM_PROVIDER)
    }

    /// The named CNG storage provider `provider`, as `ncrypt` reaches it.
    fn open_named(ncrypt: &'static N, provider: &str) -> Result<Self, SecurityStatus> {
        let raw = ncrypt.open_storage_provider(&Wide::new(provider))?;
        Ok(Self(Handle { raw, ncrypt }))
    }

    /// A key handle `raw`, which this provider's `NCrypt` answered.
    fn key(&self, raw: RawHandle) -> KeyHandle<N> {
        KeyHandle(Handle {
            raw,
            ncrypt: self.0.ncrypt,
        })
    }
}

/// An open handle to a key.
struct KeyHandle<N: NCrypt>(Handle<N>);

impl<N: NCrypt> KeyHandle<N> {
    /// Deletes the key, as `NCryptDeleteKey` does, which frees the handle
    /// where it succeeds: then it is not freed again. Where it fails, the
    /// handle is open still, and is freed as it is dropped.
    fn delete(self) -> Result<(), SecurityStatus> {
        self.0.ncrypt.delete_key(self.0.raw, NCRYPT_SILENT_FLAG)?;
        std::mem::forget(self);
        Ok(())
    }
}

/// The provider over the TPM: `MS_PLATFORM_CRYPTO_PROVIDER`.
const PLATFORM_PROVIDER: &str = "Microsoft Platform Crypto Provider";
/// The current-user software KSP: `MS_KEY_STORAGE_PROVIDER`.
#[cfg_attr(not(test), allow(dead_code))]
const SOFTWARE_KSP_PROVIDER: &str = "Microsoft Software Key Storage Provider";
/// ECDSA on P-256: `BCRYPT_ECDSA_P256_ALGORITHM`.
const ECDSA_P256: &str = "ECDSA_P256";
/// FIPS 204 ML-DSA: `BCRYPT_MLDSA_ALGORITHM`.
#[cfg_attr(not(test), allow(dead_code))]
const ML_DSA_ALGORITHM: &str = "ML-DSA";
/// Parameter set property name: `BCRYPT_PARAMETER_SET_NAME`.
#[cfg_attr(not(test), allow(dead_code))]
const PARAMETER_SET_NAME_PROPERTY: &str = "ParameterSetName";
/// Export policy property name: `NCRYPT_EXPORT_POLICY_PROPERTY`.
#[cfg_attr(not(test), allow(dead_code))]
const EXPORT_POLICY_PROPERTY: &str = "Export Policy";
/// An ECC public key, as `BCRYPT_ECCKEY_BLOB` and its point:
/// `BCRYPT_ECCPUBLIC_BLOB`.
const ECC_PUBLIC_BLOB: &str = "ECCPUBLICBLOB";
/// A PQDSA public key, as `BCRYPT_PQDSA_KEY_BLOB` + parameter set + key:
/// `BCRYPT_PQDSA_PUBLIC_BLOB`.
#[cfg_attr(not(test), allow(dead_code))]
const PQDSA_PUBLIC_BLOB: &str = "PQDSAPUBLICBLOB";
/// `BCRYPT_MLDSA_PUBLIC_MAGIC`: magic value at the start of a
/// `BCRYPT_PQDSA_KEY_BLOB` holding an ML-DSA public key.
#[cfg_attr(not(test), allow(dead_code))]
const ML_DSA_PUBLIC_MAGIC: u32 = 0x4B50_5344;
/// Byte length of the fixed `BCRYPT_PQDSA_KEY_BLOB` header:
/// `dwMagic`, `cbParameterSet`, and `cbKey` (each a little-endian `u32`).
#[cfg_attr(not(test), allow(dead_code))]
const PQDSA_KEY_BLOB_HEADER: usize = 12;

/// What the store asked of CNG, which some of CNG's answers mean
/// something only of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Doing {
    OpenProvider,
    ProbeP256,
    MakeKey,
    OpenKey,
    ExportKey,
    Sign,
    DeleteKey,
}

impl Doing {
    /// What was asked, as its user is told: "the TPM 2.0 could not ...".
    fn told(self) -> &'static str {
        match self {
            Self::OpenProvider => "open the Microsoft Platform Crypto Provider",
            Self::ProbeP256 => "make P-256 keys",
            Self::MakeKey => "make a key",
            Self::OpenKey => "open the key",
            Self::ExportKey => "give the key's public key",
            Self::Sign => "sign",
            Self::DeleteKey => "delete the key",
        }
    }

    /// Whether a key a marker names was asked for, so CNG answering it
    /// keeps no such key, or the TPM refusing it, means the key is lost.
    fn names_a_key(self) -> bool {
        matches!(
            self,
            Self::OpenKey | Self::ExportKey | Self::Sign | Self::DeleteKey
        )
    }

    /// Whether the provider was asked what it can do, so its answering it
    /// cannot means there is no hardware here to keep a key in.
    fn asks_what_it_can_do(self) -> bool {
        matches!(self, Self::OpenProvider | Self::ProbeP256 | Self::MakeKey)
    }
}

/// The hardware error CNG's answer `status` to `doing` is: by its kind,
/// and, for a key it keeps no longer or an algorithm it cannot do, by what
/// was asked, as either means something else of anything else.
fn hardware_error(status: SecurityStatus, doing: Doing) -> HardwareError {
    let no_hardware = |plainly: &str| {
        HardwareError::Unavailable(HardwareCause::NoHardware(format!("{plainly}: {status}")))
    };
    match status {
        NTE_DEVICE_NOT_READY => no_hardware("Windows finds no TPM 2.0 ready to use"),
        NTE_NOT_SUPPORTED if doing.asks_what_it_can_do() => {
            no_hardware("the TPM here makes no P-256 keys, as a TPM 1.2 does not")
        }
        TBS_E_TPM_NOT_FOUND => no_hardware("Windows finds no TPM"),
        NTE_BAD_KEYSET | NTE_NO_KEY | TPM_20_E_INTEGRITY if doing.names_a_key() => {
            HardwareError::PermanentRefusal(PermanentLossReason::WindowsKeyLost)
        }
        ERROR_NO_SUCH_LOGON_SESSION => {
            HardwareError::FixableBlock(HardwareCause::WindowsNetworkLogon)
        }
        NTE_SILENT_CONTEXT => HardwareError::FixableBlock(HardwareCause::WindowsSilentContext),
        TPM_20_E_LOCKOUT => HardwareError::FixableBlock(HardwareCause::TpmLockout),
        _ => HardwareError::Transient(anyhow!(
            "the TPM 2.0 could not {}: CNG answered {status}",
            doing.told()
        )),
    }
}

/// What the signing thread makes of CNG's answer `status` to a signature:
/// a stale handle is opened afresh, a busy TPM asked again shortly, and
/// anything else is as it is anywhere.
fn handle_failure(status: SecurityStatus) -> HandleFailure {
    match status {
        NTE_INVALID_HANDLE | TBS_E_INVALID_CONTEXT | TBS_E_SERVICE_NOT_RUNNING => {
            HandleFailure::HandleLost(anyhow!("CNG answered {status}"))
        }
        TPM_20_E_RETRY | TPM_20_E_TESTING | TPM_20_E_OBJECT_MEMORY => {
            HandleFailure::Busy(anyhow!("CNG answered {status}"))
        }
        _ => HandleFailure::Failed(failed(Doing::Sign)(status)),
    }
}

/// What each key's name starts with, before the item its marker names.
const KEY_NAME_PREFIX: &str = "ai.shaman.server-identity/";
/// `BCRYPT_ECDSA_PUBLIC_P256_MAGIC`: what a `BCRYPT_ECCKEY_BLOB` of a P-256
/// public key starts with.
const P256_PUBLIC_MAGIC: u32 = 0x3153_4345;
/// How long a `BCRYPT_ECCKEY_BLOB` is, before its point: its magic, and the
/// length of each coordinate, each a little-endian `u32`.
const ECC_KEY_BLOB_HEADER: usize = 8;

#[cfg(windows)]
const _: () = {
    use windows_sys::Win32::Security::Cryptography as C;
    assert!(P256_PUBLIC_MAGIC == C::BCRYPT_ECDSA_PUBLIC_P256_MAGIC);
    assert!(ECC_KEY_BLOB_HEADER == size_of::<C::BCRYPT_ECCKEY_BLOB>());
};

/// What CNG names the key kept as `item`.
fn key_name(item: &ItemId) -> String {
    format!("{KEY_NAME_PREFIX}{item}")
}

/// What turns CNG's answer to `doing` into a hardware error, logging CNG's
/// answer where the error's words leave it out: a refusal for good as a
/// warning, as the Secure Enclave's is.
fn failed(doing: Doing) -> impl Fn(SecurityStatus) -> HardwareError {
    move |status| {
        let error = hardware_error(status, doing);
        match &error {
            HardwareError::PermanentRefusal(_) => tracing::warn!(
                "the TPM 2.0 refuses the key for good, asked to {}: CNG answered {status}",
                doing.told()
            ),
            HardwareError::FixableBlock(_) => tracing::info!(
                "the TPM 2.0 could not {}: CNG answered {status}",
                doing.told()
            ),
            // Their words say what CNG answered already.
            HardwareError::Unavailable(_) | HardwareError::Transient(_) => {}
        }
        error
    }
}

/// The DER SubjectPublicKeyInfo of the P-256 public key `blob` holds, as
/// `NCryptExportKey` gives one as a `BCRYPT_ECCPUBLIC_BLOB`: a
/// `BCRYPT_ECCKEY_BLOB`, in Windows's own little-endian order, and the
/// point's `X` and `Y`.
fn spki_from_ecc_public_blob(blob: &[u8]) -> anyhow::Result<[u8; 91]> {
    let Some((header, point)) = blob.split_at_checked(ECC_KEY_BLOB_HEADER) else {
        bail!(
            "the TPM 2.0 gave a public key of {} bytes, too few to be one",
            blob.len()
        );
    };
    let (magic, length) = header.split_at(4);
    let magic = u32::from_le_bytes(magic.try_into()?);
    let length = u32::from_le_bytes(length.try_into()?);
    if magic != P256_PUBLIC_MAGIC {
        bail!(
            "the TPM 2.0 gave a public key that is not a P-256 key's, by its magic {magic:#010X}"
        );
    }
    if length != 32 || point.len() != 64 {
        bail!(
            "the TPM 2.0 gave a P-256 public key whose coordinates are {length} bytes each in {} \
             bytes, not 32 in 64",
            point.len()
        );
    }
    let (x, y) = point.split_at(32);
    Ok(p256_spki_from_xy(x.try_into()?, y.try_into()?))
}

impl<N: NCrypt> ProviderHandle<N> {
    /// Whether the provider makes P-256 ECDSA keys.
    fn supports_p256(&self) -> Result<(), SecurityStatus> {
        self.0
            .ncrypt
            .is_alg_supported(self.0.raw, &Wide::new(ECDSA_P256), 0)
    }

    /// A new P-256 ECDSA key of the user's, named `name`, which the provider
    /// keeps only once it is finalized.
    ///
    /// It is asked silently, as everything is. Windows documents no silent
    /// flag for `NCryptCreatePersistedKey`, though, and a provider that
    /// answers so (`NTE_BAD_FLAGS`) is asked once more without it: nothing
    /// is made, so nothing shown, until the key is finalized, which is
    /// asked silently all the same.
    fn create_key(&self, name: &str) -> Result<KeyHandle<N>, SecurityStatus> {
        self.create_algorithm_key(ECDSA_P256, Some(name))
    }

    /// A new key of `algorithm`, named `name` (or ephemeral when `name` is
    /// `None`), asked silently with fallback to `0` on `NTE_BAD_FLAGS`.
    fn create_algorithm_key(
        &self,
        algorithm: &str,
        name: Option<&str>,
    ) -> Result<KeyHandle<N>, SecurityStatus> {
        let algorithm = Wide::new(algorithm);
        let name = name.map(Wide::new);
        let create = |flags| {
            self.0
                .ncrypt
                .create_persisted_key(self.0.raw, &algorithm, name.as_ref(), flags)
        };
        let raw = match create(NCRYPT_SILENT_FLAG) {
            Err(NTE_BAD_FLAGS) => {
                tracing::warn!(
                    "a CNG provider refused to create a key silently (NTE_BAD_FLAGS), so it is \
                     asked again without the silent flag"
                );
                create(0)?
            }
            made => made?,
        };
        Ok(self.key(raw))
    }

    /// The user's key named `name`.
    fn open_key(&self, name: &str) -> Result<KeyHandle<N>, SecurityStatus> {
        let raw = self
            .0
            .ncrypt
            .open_key(self.0.raw, &Wide::new(name), NCRYPT_SILENT_FLAG)?;
        Ok(self.key(raw))
    }
}

impl<N: NCrypt> KeyHandle<N> {
    /// Makes and keeps the key, as it was asked to be made.
    fn finalize(&self) -> Result<(), SecurityStatus> {
        self.0.ncrypt.finalize_key(self.0.raw, NCRYPT_SILENT_FLAG)
    }

    /// The key, as a DER SubjectPublicKeyInfo.
    fn public_key(&self) -> Result<[u8; 91], HardwareError> {
        let blob_type = Wide::new(ECC_PUBLIC_BLOB);
        let ncrypt = self.0.ncrypt;
        let length = ncrypt
            .export_key(self.0.raw, &blob_type, None, NCRYPT_SILENT_FLAG)
            .map_err(failed(Doing::ExportKey))?;
        let mut blob = vec![0; length];
        let written = ncrypt
            .export_key(self.0.raw, &blob_type, Some(&mut blob), NCRYPT_SILENT_FLAG)
            .map_err(failed(Doing::ExportKey))?;
        blob.truncate(written);
        spki_from_ecc_public_blob(&blob).map_err(HardwareError::Transient)
    }

    /// The key's ASN.1 DER ECDSA signature of the SHA-256 digest of
    /// `message`.
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, HandleFailure> {
        let digest = ring::digest::digest(&ring::digest::SHA256, message);
        let mut signature = [0; 64];
        let written = self
            .0
            .ncrypt
            .sign_hash(
                self.0.raw,
                digest.as_ref(),
                &mut signature,
                NCRYPT_SILENT_FLAG,
            )
            .map_err(handle_failure)?;
        let unread = |error: anyhow::Error| HandleFailure::Failed(HardwareError::Transient(error));
        if written != signature.len() {
            return Err(unread(anyhow!(
                "the TPM 2.0 gave a signature of {written} bytes, not a P-256 one of 64"
            )));
        }
        let (r, s) = signature.split_at(32);
        ecdsa_der_from_rs(
            r.try_into().expect("a scalar is 32 bytes"),
            s.try_into().expect("a scalar is 32 bytes"),
        )
        .map_err(unread)
    }
}

/// A key held open with the provider it was opened through, the key's
/// handle freed first.
struct OpenedKey<N: NCrypt> {
    key: KeyHandle<N>,
    _provider: ProviderHandle<N>,
}

/// The user's key named `name`, opened, and its public key.
fn open_named<N: NCrypt>(
    ncrypt: &'static N,
    name: &str,
) -> Result<(OpenedKey<N>, [u8; 91]), HardwareError> {
    let provider = ProviderHandle::open(ncrypt).map_err(failed(Doing::OpenProvider))?;
    let key = provider.open_key(name).map_err(failed(Doing::OpenKey))?;
    let public_key = key.public_key()?;
    Ok((
        OpenedKey {
            key,
            _provider: provider,
        },
        public_key,
    ))
}

/// A new key of the user's named `name`, opened, and its public key: or why
/// not, nothing of it kept.
fn create_named<N: NCrypt>(
    ncrypt: &'static N,
    name: &str,
) -> Result<(OpenedKey<N>, [u8; 91]), HardwareError> {
    let provider = ProviderHandle::open(ncrypt).map_err(failed(Doing::OpenProvider))?;
    let key = provider.create_key(name).map_err(failed(Doing::MakeKey))?;
    let made = key
        .finalize()
        .map_err(failed(Doing::MakeKey))
        .and_then(|()| key.public_key());
    match made {
        Ok(public_key) => Ok((
            OpenedKey {
                key,
                _provider: provider,
            },
            public_key,
        )),
        Err(refused) => {
            // Kept or not, nothing will use it.
            if let Err(left) = key.delete() {
                tracing::info!(
                    "a TPM 2.0 key made but never used may be left, as {name}: CNG answered {left}"
                );
            }
            Err(refused)
        }
    }
}

/// A key, as its signing thread holds it: opened again by its name where
/// CNG answers that its handle no longer reaches it.
struct CngHandle<N: NCrypt> {
    opened: OpenedKey<N>,
    ncrypt: &'static N,
    name: String,
    public_key: [u8; 91],
}

impl<N: NCrypt> SigningHandle for CngHandle<N> {
    fn sign(&mut self, message: &[u8]) -> Result<Vec<u8>, HandleFailure> {
        self.opened.key.sign(message)
    }

    fn reopen(&mut self) -> Result<(), HardwareError> {
        let (opened, public_key) = open_named(self.ncrypt, &self.name)?;
        if public_key != self.public_key {
            return Err(HardwareError::PermanentRefusal(
                PermanentLossReason::FingerprintMismatch,
            ));
        }
        // The stale handles are freed as they are replaced.
        self.opened = opened;
        Ok(())
    }
}

/// The item a Windows TPM key is named for, of the key `key_ref` names: a
/// key of another platform's hardware is refused for good.
fn item_of(key_ref: &HardwareKeyRef) -> Result<&ItemId, HardwareError> {
    match key_ref {
        HardwareKeyRef::WindowsTpm { item } => Ok(item),
        HardwareKeyRef::MacosSecureEnclave { .. } | HardwareKeyRef::LinuxTpm { .. } => Err(
            HardwareError::PermanentRefusal(PermanentLossReason::PlatformMismatch),
        ),
    }
}

/// What makes or opens a key by its name, and gives its public key.
type OpensKey<N> = fn(&'static N, &str) -> Result<(OpenedKey<N>, [u8; 91]), HardwareError>;

/// This PC's TPM 2.0, through CNG's Platform Crypto Provider: the hardware
/// a Server on Windows keeps its identity key in.
pub(crate) struct WindowsTpmKeyStore<N: NCrypt> {
    ncrypt: &'static N,
    signing: HardwareSigning,
}

impl<N: NCrypt> WindowsTpmKeyStore<N> {
    /// The TPM 2.0 `ncrypt` reaches, its keys signing as `signing` says.
    pub(crate) fn new(ncrypt: &'static N, signing: HardwareSigning) -> Self {
        Self { ncrypt, signing }
    }

    /// What signs with the key named `name`, as `open` makes or opens it on
    /// its signing thread: [`create_named`] or [`open_named`].
    fn signer(&self, name: String, open: OpensKey<N>) -> Result<HardwareSigner, HardwareError> {
        let ncrypt = self.ncrypt;
        HardwareSigner::spawn(
            move || {
                let (opened, public_key) = open(ncrypt, &name)?;
                let handle = CngHandle {
                    opened,
                    ncrypt,
                    name,
                    public_key,
                };
                Ok((public_key.to_vec(), handle))
            },
            self.signing,
        )
    }

    /// Deletes the key named `name`, which may be gone already.
    fn delete_named(&self, name: &str) -> Result<(), HardwareError> {
        let provider = ProviderHandle::open(self.ncrypt).map_err(failed(Doing::OpenProvider))?;
        match provider.open_key(name) {
            Ok(key) => key.delete().map_err(failed(Doing::DeleteKey)),
            Err(NTE_BAD_KEYSET | NTE_NO_KEY) => Ok(()),
            // A key the TPM refuses (`TPM_20_E_INTEGRITY`, as after
            // `Clear-Tpm`) cannot be opened, so CNG cannot delete it: its
            // file under PCPKSP is left. That is answered as the refusal it
            // is rather than as a key gone, so whatever deletes it (a reset
            // giving the key up) logs what is left. The file is a blob no
            // TPM will load again, so leaving it costs only its space.
            Err(status) => Err(failed(Doing::OpenKey)(status)),
        }
    }
}

impl<N: NCrypt> HardwareKeyStore for WindowsTpmKeyStore<N> {
    fn backend_name(&self) -> &'static str {
        TPM
    }

    fn probe(&self) -> HardwareProbe {
        let probed = ProviderHandle::open(self.ncrypt)
            .map_err(failed(Doing::OpenProvider))
            .and_then(|provider| provider.supports_p256().map_err(failed(Doing::ProbeP256)));
        match probed {
            Ok(()) => HardwareProbe::Available,
            Err(HardwareError::Unavailable(cause)) => HardwareProbe::Unavailable(cause),
            Err(HardwareError::FixableBlock(cause)) => HardwareProbe::FixableBlock(cause),
            Err(other) => HardwareProbe::Transient(other.to_string()),
        }
    }

    /// CNG shows its user no label for a key, so `label` is kept nowhere:
    /// the key's name says whose it is.
    fn create(&self, _label: &str) -> Result<(HardwareKeyRef, IdentitySigner), HardwareError> {
        let item = ItemId::random();
        let name = key_name(&item);
        let signer = self.signer(name.clone(), create_named)?;
        // A signer refused is dropped, its handle closed, before the key is
        // deleted.
        match IdentitySigner::new(signer) {
            Ok(signer) => Ok((HardwareKeyRef::WindowsTpm { item }, signer)),
            Err(refused) => {
                if let Err(left) = self.delete_named(&name) {
                    tracing::warn!(
                        "a TPM 2.0 key made but never used is left, as {name}: {left:#}"
                    );
                }
                Err(HardwareError::Transient(refused))
            }
        }
    }

    fn open(&self, key_ref: &HardwareKeyRef) -> Result<IdentitySigner, HardwareError> {
        let name = key_name(item_of(key_ref)?);
        IdentitySigner::new(self.signer(name, open_named)?).map_err(HardwareError::Transient)
    }

    fn delete(&self, key_ref: &HardwareKeyRef) -> Result<(), HardwareError> {
        self.delete_named(&key_name(item_of(key_ref)?))
    }
}

/// CNG itself, through `ncrypt.dll`.
#[cfg(windows)]
pub(crate) struct WindowsNCrypt;

/// What a CNG function's `SECURITY_STATUS` says: `ERROR_SUCCESS`, or why
/// not.
#[cfg(windows)]
fn answered(status: windows_sys::core::HRESULT) -> Result<(), SecurityStatus> {
    if status == 0 {
        Ok(())
    } else {
        Err(SecurityStatus(status))
    }
}

/// The length of a buffer `length` bytes long, as CNG is told it: never
/// more than it is, so CNG reads and writes within it.
#[cfg(windows)]
fn told_length(length: usize) -> u32 {
    u32::try_from(length).unwrap_or(u32::MAX)
}

#[cfg(windows)]
impl NCrypt for WindowsNCrypt {
    fn open_storage_provider(&self, provider: &Wide) -> Result<RawHandle, SecurityStatus> {
        let mut handle = 0;
        // SAFETY: `handle` is a place for the provider's handle, and
        // `provider` a NUL-terminated string that outlives the call.
        answered(unsafe {
            windows_sys::Win32::Security::Cryptography::NCryptOpenStorageProvider(
                &mut handle,
                provider.as_ptr(),
                0,
            )
        })?;
        Ok(handle)
    }

    fn is_alg_supported(
        &self,
        provider: RawHandle,
        algorithm: &Wide,
        flags: u32,
    ) -> Result<(), SecurityStatus> {
        // SAFETY: `provider` is an open provider handle, and `algorithm` a
        // NUL-terminated string that outlives the call.
        answered(unsafe {
            windows_sys::Win32::Security::Cryptography::NCryptIsAlgSupported(
                provider,
                algorithm.as_ptr(),
                flags,
            )
        })
    }

    fn create_persisted_key(
        &self,
        provider: RawHandle,
        algorithm: &Wide,
        name: Option<&Wide>,
        flags: u32,
    ) -> Result<RawHandle, SecurityStatus> {
        let mut key = 0;
        let name_ptr = name.map_or(std::ptr::null(), Wide::as_ptr);
        // SAFETY: `provider` is an open provider handle, `key` a place for
        // the key's handle, `algorithm` a NUL-terminated string that outlives
        // the call, and `name_ptr` either NULL (for an ephemeral key) or a
        // NUL-terminated string that outlives the call. No legacy key spec is
        // asked for.
        answered(unsafe {
            windows_sys::Win32::Security::Cryptography::NCryptCreatePersistedKey(
                provider,
                &mut key,
                algorithm.as_ptr(),
                name_ptr,
                0,
                flags,
            )
        })?;
        Ok(key)
    }

    fn set_property(
        &self,
        object: RawHandle,
        property: &Wide,
        value: &[u8],
        flags: u32,
    ) -> Result<(), SecurityStatus> {
        let value_len = u32::try_from(value.len()).map_err(|_| NTE_INVALID_PARAMETER)?;
        // SAFETY: `object` is an open CNG handle, `property` is a
        // NUL-terminated UTF-16 string that outlives the call, and `value` is
        // readable for `value_len` bytes.
        answered(unsafe {
            windows_sys::Win32::Security::Cryptography::NCryptSetProperty(
                object,
                property.as_ptr(),
                value.as_ptr(),
                value_len,
                flags,
            )
        })
    }

    fn finalize_key(&self, key: RawHandle, flags: u32) -> Result<(), SecurityStatus> {
        // SAFETY: `key` is an open key handle.
        answered(unsafe {
            windows_sys::Win32::Security::Cryptography::NCryptFinalizeKey(key, flags)
        })
    }

    fn open_key(
        &self,
        provider: RawHandle,
        name: &Wide,
        flags: u32,
    ) -> Result<RawHandle, SecurityStatus> {
        let mut key = 0;
        // SAFETY: `provider` is an open provider handle, `key` a place for
        // the key's handle, and `name` a NUL-terminated string that
        // outlives the call. No legacy key spec is asked for.
        answered(unsafe {
            windows_sys::Win32::Security::Cryptography::NCryptOpenKey(
                provider,
                &mut key,
                name.as_ptr(),
                0,
                flags,
            )
        })?;
        Ok(key)
    }

    fn export_key(
        &self,
        key: RawHandle,
        blob_type: &Wide,
        output: Option<&mut [u8]>,
        flags: u32,
    ) -> Result<usize, SecurityStatus> {
        let (output, capacity) = match output {
            Some(output) => (output.as_mut_ptr(), told_length(output.len())),
            None => (std::ptr::null_mut(), 0),
        };
        let mut written = 0;
        // SAFETY: `key` is an open key handle, `blob_type` a NUL-terminated
        // string that outlives the call, and `output`, where it is not
        // null, writable for `capacity` bytes; given null, CNG writes only
        // how long the blob is to `written`. No key encrypts the export,
        // and no parameters are given.
        answered(unsafe {
            windows_sys::Win32::Security::Cryptography::NCryptExportKey(
                key,
                0,
                blob_type.as_ptr(),
                std::ptr::null(),
                output,
                capacity,
                &mut written,
                flags,
            )
        })?;
        Ok(usize::try_from(written).expect("a u32 fits a usize on Windows"))
    }

    fn sign_hash(
        &self,
        key: RawHandle,
        digest: &[u8],
        signature: &mut [u8],
        flags: u32,
    ) -> Result<usize, SecurityStatus> {
        let mut written = 0;
        // SAFETY: `key` is an open key handle, `digest` readable and
        // `signature` writable for the lengths CNG is told, which are
        // never more than theirs; ECDSA takes no padding information.
        answered(unsafe {
            windows_sys::Win32::Security::Cryptography::NCryptSignHash(
                key,
                std::ptr::null(),
                digest.as_ptr(),
                told_length(digest.len()),
                signature.as_mut_ptr(),
                told_length(signature.len()),
                &mut written,
                flags,
            )
        })?;
        Ok(usize::try_from(written).expect("a u32 fits a usize on Windows"))
    }

    fn sign_pqdsa(
        &self,
        key: RawHandle,
        message: &[u8],
        context: &[u8],
        signature: &mut [u8],
        flags: u32,
    ) -> Result<usize, SecurityStatus> {
        /// Mirrors Windows `BCRYPT_PQDSA_PADDING_INFO` (`bcrypt.h`).
        #[repr(C)]
        struct BcryptPqdsaPaddingInfo {
            pb_ctx: *const u8,
            cb_ctx: u32,
            psz_prehash_alg_id: *const u16,
        }

        let msg_len = u32::try_from(message.len()).map_err(|_| NTE_INVALID_PARAMETER)?;
        let sig_len = u32::try_from(signature.len()).map_err(|_| NTE_INVALID_PARAMETER)?;
        let mut written = 0;
        let padding = if context.is_empty() {
            None
        } else {
            let cb_ctx = u32::try_from(context.len()).map_err(|_| NTE_INVALID_PARAMETER)?;
            Some(BcryptPqdsaPaddingInfo {
                pb_ctx: context.as_ptr(),
                cb_ctx,
                psz_prehash_alg_id: std::ptr::null(),
            })
        };
        let (padding_ptr, effective_flags) = match &padding {
            Some(info) => (
                (&raw const *info).cast::<std::ffi::c_void>(),
                flags | NCRYPT_PAD_PQDSA_FLAG,
            ),
            None => (std::ptr::null(), flags),
        };
        // SAFETY: `key` is an open key handle, `padding_ptr` is either NULL
        // (pure ML-DSA with empty context) or points to a live
        // `BCRYPT_PQDSA_PADDING_INFO` whose `pb_ctx` outlives the call, and
        // `message` / `signature` are valid for the exact checked `u32` lengths
        // passed.
        answered(unsafe {
            windows_sys::Win32::Security::Cryptography::NCryptSignHash(
                key,
                padding_ptr,
                message.as_ptr(),
                msg_len,
                signature.as_mut_ptr(),
                sig_len,
                &mut written,
                effective_flags,
            )
        })?;
        Ok(usize::try_from(written).expect("a u32 fits a usize on Windows"))
    }

    fn delete_key(&self, key: RawHandle, flags: u32) -> Result<(), SecurityStatus> {
        // SAFETY: `key` is an open key handle, which CNG frees where it
        // deletes the key, as the caller then never uses it again.
        answered(unsafe { windows_sys::Win32::Security::Cryptography::NCryptDeleteKey(key, flags) })
    }

    fn free_object(&self, handle: RawHandle) -> Result<(), SecurityStatus> {
        // SAFETY: `handle` is open, and the caller never uses it again.
        answered(unsafe { windows_sys::Win32::Security::Cryptography::NCryptFreeObject(handle) })
    }
}

/// The TPM 2.0 of the PC this Server runs on.
#[cfg(windows)]
pub(crate) fn platform_windows_tpm(signing: HardwareSigning) -> Arc<dyn HardwareKeyStore> {
    static NCRYPT: WindowsNCrypt = WindowsNCrypt;
    Arc::new(WindowsTpmKeyStore::new(&NCRYPT, signing))
}

// ---------------------------------------------------------------------------
// Post-quantum Windows IdentityBackend: TPM P-256 + Software KSP / DPAPI
// (ADR-0115, ADR-0116, Spec #1130, #1135)
// ---------------------------------------------------------------------------

/// Human-readable storage labels matching `StorageReference::storage_name`.
#[cfg_attr(not(test), allow(dead_code))]
const WINDOWS_HYBRID_KSP_LABEL: &str = "the TPM and Windows Software Key Storage Provider";
#[cfg_attr(not(test), allow(dead_code))]
const WINDOWS_HYBRID_DPAPI_LABEL: &str = "the TPM and Windows DPAPI storage";
#[cfg_attr(not(test), allow(dead_code))]
const WINDOWS_SOFTWARE_KSP_LABEL: &str = "the Windows Software Key Storage Provider";
#[cfg_attr(not(test), allow(dead_code))]
const WINDOWS_DPAPI_LABEL: &str = "Windows DPAPI storage";

/// Domain-separated optional entropy passed to DPAPI so an ML-DSA-65 hybrid
/// seed blob and an ML-DSA-87 software seed blob can never be swapped or
/// unwrapped as each other.
#[cfg_attr(not(test), allow(dead_code))]
const DPAPI_ENTROPY_ML_DSA_65: &[u8] = b"shaman-identity-dpapi-ml-dsa-65-v1";
#[cfg_attr(not(test), allow(dead_code))]
const DPAPI_ENTROPY_ML_DSA_87: &[u8] = b"shaman-identity-dpapi-ml-dsa-87-v1";
#[cfg_attr(not(test), allow(dead_code))]
const DPAPI_DESCR_ML_DSA_65: &str = "Shaman server identity ML-DSA-65 seed";
#[cfg_attr(not(test), allow(dead_code))]
const DPAPI_DESCR_ML_DSA_87: &str = "Shaman server identity ML-DSA-87 seed";

/// A structured Win32 / DPAPI error code returned by `GetLastError()`.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Win32Error(pub(crate) u32);

#[cfg_attr(not(test), allow(dead_code))]
impl Win32Error {
    fn name(self) -> Option<&'static str> {
        NAMED_WIN32
            .iter()
            .find(|(code, _)| *code == self)
            .map(|(_, name)| *name)
    }
}

impl fmt::Display for Win32Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(name) => write!(formatter, "{name} ({:#010X})", self.0),
            None => write!(formatter, "{:#010X}", self.0),
        }
    }
}

impl fmt::Debug for Win32Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

#[cfg_attr(not(test), allow(dead_code))]
const WIN32_ERROR_ACCESS_DENIED: Win32Error = Win32Error(5);
#[cfg_attr(not(test), allow(dead_code))]
const WIN32_ERROR_INVALID_DATA: Win32Error = Win32Error(13);
#[cfg_attr(not(test), allow(dead_code))]
const WIN32_ERROR_NOT_LOGGED_ON: Win32Error = Win32Error(1245);
#[cfg_attr(not(test), allow(dead_code))]
const WIN32_ERROR_NO_SUCH_LOGON_SESSION: Win32Error = Win32Error(1312);
#[cfg_attr(not(test), allow(dead_code))]
const WIN32_ERROR_LOGON_FAILURE: Win32Error = Win32Error(1326);
#[cfg_attr(not(test), allow(dead_code))]
const WIN32_ERROR_DECRYPTION_FAILED: Win32Error = Win32Error(6001);
#[cfg_attr(not(test), allow(dead_code))]
const WIN32_HRESULT_ACCESS_DENIED: Win32Error = Win32Error(0x8007_0005);
#[cfg_attr(not(test), allow(dead_code))]
const WIN32_HRESULT_INVALID_DATA: Win32Error = Win32Error(0x8007_000D);
#[cfg_attr(not(test), allow(dead_code))]
const WIN32_HRESULT_NO_SUCH_LOGON_SESSION: Win32Error = Win32Error(0x8007_0520);
#[cfg_attr(not(test), allow(dead_code))]
const WIN32_NTE_BAD_DATA: Win32Error = Win32Error(0x8009_0005);
#[cfg_attr(not(test), allow(dead_code))]
const WIN32_NTE_BAD_KEY_STATE: Win32Error = Win32Error(0x8009_000B);
#[cfg_attr(not(test), allow(dead_code))]
const WIN32_NTE_SILENT_CONTEXT: Win32Error = Win32Error(0x8009_0022);
#[cfg_attr(not(test), allow(dead_code))]
const WIN32_CRYPT_E_ASN1_EOD: Win32Error = Win32Error(0x8009_3102);
#[cfg_attr(not(test), allow(dead_code))]
const WIN32_CRYPT_E_ASN1_CORRUPT: Win32Error = Win32Error(0x8009_3103);
#[cfg_attr(not(test), allow(dead_code))]
const WIN32_CRYPT_E_ASN1_BADTAG: Win32Error = Win32Error(0x8009_310B);

#[cfg_attr(not(test), allow(dead_code))]
const NAMED_WIN32: [(Win32Error, &str); 15] = [
    (WIN32_ERROR_ACCESS_DENIED, "ERROR_ACCESS_DENIED"),
    (WIN32_ERROR_INVALID_DATA, "ERROR_INVALID_DATA"),
    (WIN32_ERROR_NOT_LOGGED_ON, "ERROR_NOT_LOGGED_ON"),
    (
        WIN32_ERROR_NO_SUCH_LOGON_SESSION,
        "ERROR_NO_SUCH_LOGON_SESSION",
    ),
    (WIN32_ERROR_LOGON_FAILURE, "ERROR_LOGON_FAILURE"),
    (WIN32_ERROR_DECRYPTION_FAILED, "ERROR_DECRYPTION_FAILED"),
    (WIN32_HRESULT_ACCESS_DENIED, "E_ACCESSDENIED"),
    (WIN32_HRESULT_INVALID_DATA, "HRESULT(ERROR_INVALID_DATA)"),
    (
        WIN32_HRESULT_NO_SUCH_LOGON_SESSION,
        "HRESULT(ERROR_NO_SUCH_LOGON_SESSION)",
    ),
    (WIN32_NTE_BAD_DATA, "NTE_BAD_DATA"),
    (WIN32_NTE_BAD_KEY_STATE, "NTE_BAD_KEY_STATE"),
    (WIN32_NTE_SILENT_CONTEXT, "NTE_SILENT_CONTEXT"),
    (WIN32_CRYPT_E_ASN1_EOD, "CRYPT_E_ASN1_EOD"),
    (WIN32_CRYPT_E_ASN1_CORRUPT, "CRYPT_E_ASN1_CORRUPT"),
    (WIN32_CRYPT_E_ASN1_BADTAG, "CRYPT_E_ASN1_BADTAG"),
];

#[cfg(windows)]
const _: () = {
    use windows_sys::Win32::Foundation as F;
    assert!(WIN32_ERROR_ACCESS_DENIED.0 == F::ERROR_ACCESS_DENIED);
    assert!(WIN32_ERROR_INVALID_DATA.0 == F::ERROR_INVALID_DATA);
    assert!(WIN32_ERROR_NOT_LOGGED_ON.0 == F::ERROR_NOT_LOGGED_ON);
    assert!(WIN32_ERROR_NO_SUCH_LOGON_SESSION.0 == F::ERROR_NO_SUCH_LOGON_SESSION);
    assert!(WIN32_ERROR_LOGON_FAILURE.0 == F::ERROR_LOGON_FAILURE);
    assert!(WIN32_ERROR_DECRYPTION_FAILED.0 == F::ERROR_DECRYPTION_FAILED);
    assert!(WIN32_HRESULT_ACCESS_DENIED.0 == F::E_ACCESSDENIED.cast_unsigned());
    assert!(WIN32_HRESULT_INVALID_DATA.0 == (0x8007_0000 | F::ERROR_INVALID_DATA));
    assert!(
        WIN32_HRESULT_NO_SUCH_LOGON_SESSION.0 == (0x8007_0000 | F::ERROR_NO_SUCH_LOGON_SESSION)
    );
    assert!(WIN32_NTE_BAD_DATA.0 == F::NTE_BAD_DATA.cast_unsigned());
    assert!(WIN32_NTE_BAD_KEY_STATE.0 == F::NTE_BAD_KEY_STATE.cast_unsigned());
    assert!(WIN32_NTE_SILENT_CONTEXT.0 == F::NTE_SILENT_CONTEXT.cast_unsigned());
    assert!(WIN32_CRYPT_E_ASN1_EOD.0 == F::CRYPT_E_ASN1_EOD.cast_unsigned());
    assert!(WIN32_CRYPT_E_ASN1_CORRUPT.0 == F::CRYPT_E_ASN1_CORRUPT.cast_unsigned());
    assert!(WIN32_CRYPT_E_ASN1_BADTAG.0 == F::CRYPT_E_ASN1_BADTAG.cast_unsigned());
};

/// Current-user Windows DPAPI (`CryptProtectData` / `CryptUnprotectData` with
/// `CRYPTPROTECT_UI_FORBIDDEN`), injectable so DPAPI custody and error paths are
/// tested deterministically on every platform.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) trait Dpapi: Send + Sync + 'static {
    /// Protects `plaintext` under the current Windows user's DPAPI credentials
    /// with domain `entropy` and description `description`, never displaying UI.
    fn protect(
        &self,
        plaintext: &[u8],
        entropy: &[u8],
        description: &Wide,
    ) -> Result<Vec<u8>, Win32Error>;

    /// Unprotects a current-user DPAPI blob with matching domain `entropy`,
    /// never displaying UI, returning a zeroizing plaintext buffer.
    fn unprotect(&self, protected: &[u8], entropy: &[u8])
    -> Result<Zeroizing<Vec<u8>>, Win32Error>;
}

/// Real Windows DPAPI backed by `crypt32.dll` (`CryptProtectData` /
/// `CryptUnprotectData`), always passing `CRYPTPROTECT_UI_FORBIDDEN` and
/// zeroizing `LocalAlloc` plaintext buffers before `LocalFree`.
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) struct WindowsDpapi;

#[cfg(windows)]
struct LocalAllocGuard {
    ptr: *mut u8,
    len: usize,
    sensitive: bool,
}

#[cfg(windows)]
impl Drop for LocalAllocGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            if self.sensitive && self.len > 0 {
                // SAFETY: `self.ptr` points to `self.len` writable bytes
                // allocated by `CryptUnprotectData` via `LocalAlloc`.
                let slice = unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) };
                zeroize::Zeroize::zeroize(slice);
            }
            // SAFETY: `self.ptr` was allocated by `CryptProtectData` /
            // `CryptUnprotectData` and must be freed once with `LocalFree`.
            unsafe {
                windows_sys::Win32::Foundation::LocalFree(self.ptr.cast());
            }
        }
    }
}

#[cfg(windows)]
impl Dpapi for WindowsDpapi {
    fn protect(
        &self,
        plaintext: &[u8],
        entropy: &[u8],
        description: &Wide,
    ) -> Result<Vec<u8>, Win32Error> {
        use windows_sys::Win32::{
            Foundation::GetLastError,
            Security::Cryptography::{CRYPT_INTEGER_BLOB, CryptProtectData},
        };

        let in_len = u32::try_from(plaintext.len()).map_err(|_| WIN32_ERROR_INVALID_DATA)?;
        let entropy_len = u32::try_from(entropy.len()).map_err(|_| WIN32_ERROR_INVALID_DATA)?;
        let data_in = CRYPT_INTEGER_BLOB {
            cbData: in_len,
            pbData: plaintext.as_ptr().cast_mut(),
        };
        let entropy_blob = CRYPT_INTEGER_BLOB {
            cbData: entropy_len,
            pbData: entropy.as_ptr().cast_mut(),
        };
        let mut data_out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: `data_in`, `entropy_blob`, and `description` outlive the call;
        // `data_out` receives a `LocalAlloc`-backed buffer on success.
        let ok = unsafe {
            CryptProtectData(
                &data_in,
                description.as_ptr(),
                if entropy.is_empty() {
                    std::ptr::null()
                } else {
                    &entropy_blob
                },
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut data_out,
            )
        };
        if ok == 0 {
            // SAFETY: `GetLastError` reads the calling thread's last Win32 error.
            return Err(Win32Error(unsafe { GetLastError() }));
        }
        let len = usize::try_from(data_out.cbData).expect("a u32 fits a usize on Windows");
        let guard = LocalAllocGuard {
            ptr: data_out.pbData,
            len,
            sensitive: false,
        };
        if len == 0 || guard.ptr.is_null() {
            return Err(WIN32_ERROR_INVALID_DATA);
        }
        // SAFETY: `CryptProtectData` succeeded and returned `len` readable bytes.
        let bytes = unsafe { std::slice::from_raw_parts(guard.ptr, len) }.to_vec();
        drop(guard);
        Ok(bytes)
    }

    fn unprotect(
        &self,
        protected: &[u8],
        entropy: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, Win32Error> {
        use windows_sys::Win32::{
            Foundation::GetLastError,
            Security::Cryptography::{CRYPT_INTEGER_BLOB, CryptUnprotectData},
        };

        if protected.is_empty() {
            return Err(WIN32_ERROR_INVALID_DATA);
        }
        let in_len = u32::try_from(protected.len()).map_err(|_| WIN32_ERROR_INVALID_DATA)?;
        let entropy_len = u32::try_from(entropy.len()).map_err(|_| WIN32_ERROR_INVALID_DATA)?;
        let data_in = CRYPT_INTEGER_BLOB {
            cbData: in_len,
            pbData: protected.as_ptr().cast_mut(),
        };
        let entropy_blob = CRYPT_INTEGER_BLOB {
            cbData: entropy_len,
            pbData: entropy.as_ptr().cast_mut(),
        };
        let mut data_out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: `data_in` and `entropy_blob` outlive the call; `ppszDataDescr`
        // is NULL so Windows allocates no description string; `data_out` receives
        // a `LocalAlloc`-backed plaintext buffer freed and zeroized by `guard`.
        let ok = unsafe {
            CryptUnprotectData(
                &data_in,
                std::ptr::null_mut(),
                if entropy.is_empty() {
                    std::ptr::null()
                } else {
                    &entropy_blob
                },
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut data_out,
            )
        };
        if ok == 0 {
            // SAFETY: `GetLastError` reads the calling thread's last Win32 error.
            return Err(Win32Error(unsafe { GetLastError() }));
        }
        let len = usize::try_from(data_out.cbData).expect("a u32 fits a usize on Windows");
        let guard = LocalAllocGuard {
            ptr: data_out.pbData,
            len,
            sensitive: true,
        };
        if len == 0 || guard.ptr.is_null() {
            return Err(WIN32_ERROR_INVALID_DATA);
        }
        // SAFETY: `CryptUnprotectData` succeeded and returned `len` readable bytes.
        let plaintext =
            Zeroizing::new(unsafe { std::slice::from_raw_parts(guard.ptr, len) }.to_vec());
        drop(guard);
        Ok(plaintext)
    }
}

/// FIPS 204 ML-DSA parameter sets used by Windows Software KSP.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MlDsaParamSet {
    MlDsa65,
    MlDsa87,
}

#[cfg_attr(not(test), allow(dead_code))]
impl MlDsaParamSet {
    const fn cng_name(self) -> &'static str {
        match self {
            Self::MlDsa65 => "65",
            Self::MlDsa87 => "87",
        }
    }

    const fn display_name(self) -> &'static str {
        match self {
            Self::MlDsa65 => "ML-DSA-65",
            Self::MlDsa87 => "ML-DSA-87",
        }
    }

    const fn public_key_len(self) -> usize {
        match self {
            Self::MlDsa65 => ML_DSA_65_PUBLIC_KEY_LEN,
            Self::MlDsa87 => ML_DSA_87_PUBLIC_KEY_LEN,
        }
    }

    const fn signature_len(self) -> usize {
        match self {
            Self::MlDsa65 => ML_DSA_65_SIGNATURE_LEN,
            Self::MlDsa87 => ML_DSA_87_SIGNATURE_LEN,
        }
    }
}

/// Why parsing a `BCRYPT_PQDSA_KEY_BLOB` exported from Windows CNG failed.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum PqdsaBlobError {
    AlgorithmMismatch(String),
    Corrupt(String),
}

/// Parses and validates a `BCRYPT_PQDSA_KEY_BLOB` exported as `PQDSAPUBLICBLOB`
/// for `expected`, returning the exact raw FIPS 204 public key bytes.
#[cfg_attr(not(test), allow(dead_code))]
fn parse_mldsa_public_blob(
    blob: &[u8],
    expected: MlDsaParamSet,
) -> Result<Vec<u8>, PqdsaBlobError> {
    let Some((header, rest)) = blob.split_at_checked(PQDSA_KEY_BLOB_HEADER) else {
        return Err(PqdsaBlobError::Corrupt(format!(
            "the Windows Software Key Storage Provider gave a PQDSA public key blob of {} bytes, \
             shorter than the {PQDSA_KEY_BLOB_HEADER}-byte header",
            blob.len()
        )));
    };
    let magic = u32::from_le_bytes(header[0..4].try_into().expect("4 bytes"));
    let cb_param_set = u32::from_le_bytes(header[4..8].try_into().expect("4 bytes")) as usize;
    let cb_key = u32::from_le_bytes(header[8..12].try_into().expect("4 bytes")) as usize;

    if magic != ML_DSA_PUBLIC_MAGIC {
        return Err(PqdsaBlobError::AlgorithmMismatch(format!(
            "the Windows Software Key Storage Provider gave a public key with magic \
             {magic:#010X}, not ML-DSA ({ML_DSA_PUBLIC_MAGIC:#010X})"
        )));
    }
    if cb_param_set == 0 || !cb_param_set.is_multiple_of(2) {
        return Err(PqdsaBlobError::Corrupt(format!(
            "the Windows Software Key Storage Provider gave an invalid parameter set byte length \
             ({cb_param_set})"
        )));
    }
    let Some(expected_rest_len) = cb_param_set.checked_add(cb_key) else {
        return Err(PqdsaBlobError::Corrupt(
            "PQDSA public key blob lengths overflowed".to_owned(),
        ));
    };
    if rest.len() != expected_rest_len {
        return Err(PqdsaBlobError::Corrupt(format!(
            "PQDSA public key blob body is {} bytes, expected {expected_rest_len} \
             (cbParameterSet={cb_param_set}, cbKey={cb_key})",
            rest.len()
        )));
    }

    let (param_bytes, key_bytes) = rest.split_at(cb_param_set);
    let mut units: Vec<u16> = param_bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&chunk| u16::from_le_bytes(chunk))
        .collect();
    if units.last() == Some(&0) {
        units.pop();
    }
    if units.contains(&0) {
        return Err(PqdsaBlobError::Corrupt(
            "PQDSA public key blob parameter set contains an embedded NUL".to_owned(),
        ));
    }
    let param_name = String::from_utf16(&units).map_err(|_| {
        PqdsaBlobError::Corrupt(
            "PQDSA public key blob parameter set is not valid UTF-16".to_owned(),
        )
    })?;
    if param_name != expected.cng_name() {
        return Err(PqdsaBlobError::AlgorithmMismatch(format!(
            "expected {} parameter set {:?}, but the Windows Software Key Storage Provider \
             returned {:?}",
            expected.display_name(),
            expected.cng_name(),
            param_name
        )));
    }
    if key_bytes.len() != expected.public_key_len() {
        return Err(PqdsaBlobError::Corrupt(format!(
            "expected {}-byte {} public key, got {} bytes",
            expected.public_key_len(),
            expected.display_name(),
            key_bytes.len()
        )));
    }
    Ok(key_bytes.to_vec())
}

/// What operation was asked of the Windows Software Key Storage Provider.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KspDoing {
    OpenProvider,
    ProbeMlDsa,
    MakeKey,
    SetParameterSet,
    SetExportPolicy,
    FinalizeKey,
    OpenKey,
    ExportKey,
    Sign,
    DeleteKey,
}

#[cfg_attr(not(test), allow(dead_code))]
impl KspDoing {
    const fn told(self) -> &'static str {
        match self {
            Self::OpenProvider => "open the Windows Software Key Storage Provider",
            Self::ProbeMlDsa => "check ML-DSA support",
            Self::MakeKey => "create an ML-DSA key",
            Self::SetParameterSet => "select the ML-DSA parameter set",
            Self::SetExportPolicy => "mark the ML-DSA key non-exportable",
            Self::FinalizeKey => "finalize the ML-DSA key",
            Self::OpenKey => "open the ML-DSA key",
            Self::ExportKey => "export the ML-DSA public key",
            Self::Sign => "sign with the ML-DSA key",
            Self::DeleteKey => "delete the ML-DSA key",
        }
    }

    const fn names_a_key(self) -> bool {
        matches!(
            self,
            Self::OpenKey | Self::ExportKey | Self::Sign | Self::DeleteKey
        )
    }

    /// Whether `NTE_NOT_SUPPORTED` / `NTE_BAD_ALGID` on this call during
    /// probe or creation confirms that this Windows version's Software KSP
    /// does not support the requested ML-DSA parameter set / signing mode,
    /// permitting descent to DPAPI.
    const fn confirms_ml_dsa_unsupported(self) -> bool {
        matches!(
            self,
            Self::ProbeMlDsa
                | Self::MakeKey
                | Self::SetParameterSet
                | Self::FinalizeKey
                | Self::Sign
        )
    }
}

/// Returns whether `status` returned by `doing` during probe or creation
/// confirms that the Windows Software KSP lacks ML-DSA support.
#[cfg_attr(not(test), allow(dead_code))]
const fn is_ksp_ml_dsa_unsupported(status: SecurityStatus, doing: KspDoing) -> bool {
    matches!(status, NTE_NOT_SUPPORTED | NTE_BAD_ALGID) && doing.confirms_ml_dsa_unsupported()
}

/// What operation was asked of Windows DPAPI.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DpapiDoing {
    ProbeProtect,
    ProbeUnprotect,
    Protect,
    UnprotectExisting,
}

#[cfg_attr(not(test), allow(dead_code))]
impl DpapiDoing {
    const fn told(self) -> &'static str {
        match self {
            Self::ProbeProtect | Self::Protect => "protect the ML-DSA seed with Windows DPAPI",
            Self::ProbeUnprotect | Self::UnprotectExisting => {
                "unprotect the ML-DSA seed with Windows DPAPI"
            }
        }
    }
}

/// Converts a Platform Crypto Provider CNG status during probe into a
/// [`CapabilityProbeResult`] using structured error codes alone.
#[cfg_attr(not(test), allow(dead_code))]
fn pcp_probe_error(status: SecurityStatus, doing: Doing) -> CapabilityProbeResult {
    match status {
        NTE_DEVICE_NOT_READY => CapabilityProbeResult::ConfirmedUnsupported {
            reason: UnsupportedReason::NoHardware,
            detail: format!("Windows finds no TPM 2.0 ready to use: {status}"),
            remedy: Some(
                "Turn on TPM 2.0 in the firmware settings, or give this virtual machine one, and \
                 try again."
                    .to_owned(),
            ),
        },
        TBS_E_TPM_NOT_FOUND => CapabilityProbeResult::ConfirmedUnsupported {
            reason: UnsupportedReason::NoHardware,
            detail: format!("Windows finds no TPM: {status}"),
            remedy: Some(
                "Turn on TPM 2.0 in the firmware settings, or give this virtual machine one, and \
                 try again."
                    .to_owned(),
            ),
        },
        NTE_NOT_SUPPORTED | NTE_BAD_ALGID if doing.asks_what_it_can_do() => {
            CapabilityProbeResult::ConfirmedUnsupported {
                reason: UnsupportedReason::NoHardware,
                detail: format!(
                    "the TPM here makes no P-256 keys, as a TPM 1.2 does not: {status}"
                ),
                remedy: Some(
                    "Turn on TPM 2.0 in the firmware settings, or give this virtual machine one, \
                     and try again."
                        .to_owned(),
                ),
            }
        }
        ERROR_NO_SUCH_LOGON_SESSION => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::NetworkLogon,
            detail: format!("a network logon cannot reach the TPM: {status}"),
            remediation: HardwareCause::WindowsNetworkLogon.remediation().to_owned(),
        },
        NTE_SILENT_CONTEXT => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::InteractivePromptRequired,
            detail: format!("Windows asks to show a prompt before using the TPM: {status}"),
            remediation: HardwareCause::WindowsSilentContext.remediation().to_owned(),
        },
        TPM_20_E_LOCKOUT => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::TpmLockout,
            detail: format!(
                "the TPM has locked itself out after too many failed authorizations: {status}"
            ),
            remediation: HardwareCause::TpmLockout.remediation().to_owned(),
        },
        TPM_20_E_RETRY | TPM_20_E_TESTING | TPM_20_E_OBJECT_MEMORY => {
            CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::Busy,
                detail: format!(
                    "the TPM stayed busy while asked to {}: {status}",
                    doing.told()
                ),
                remediation: HardwareCause::TpmBusy.remediation().to_owned(),
            }
        }
        NTE_PERM | E_ACCESSDENIED => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::PermissionDenied,
            detail: format!(
                "access to the TPM was denied while asked to {}: {status}",
                doing.told()
            ),
            remediation: "Check this user's TPM access permissions and try again.".to_owned(),
        },
        _ => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::UnknownSupport,
            detail: format!(
                "the TPM 2.0 could not {}: CNG answered {status}",
                doing.told()
            ),
            remediation: "Check the TPM in tpm.msc and try again.".to_owned(),
        },
    }
}

/// Converts a Platform Crypto Provider CNG status during create/open/delete
/// into a [`BackendError`] using structured error codes alone.
#[cfg_attr(not(test), allow(dead_code))]
fn pcp_backend_error(status: SecurityStatus, doing: Doing) -> BackendError {
    match status {
        NTE_DEVICE_NOT_READY | TBS_E_TPM_NOT_FOUND => BackendError::Blocked {
            cause: CustodyBlockCause::TemporarilyMissingDevice,
            detail: format!("Windows finds no TPM 2.0 ready to use: {status}"),
            remediation: "Turn on TPM 2.0 in the firmware settings, or give this virtual machine \
                          one, and try again."
                .to_owned(),
        },
        NTE_NOT_SUPPORTED | NTE_BAD_ALGID => {
            if doing.names_a_key() {
                BackendError::Blocked {
                    cause: CustodyBlockCause::OsSupportLost,
                    detail: format!(
                        "the TPM provider refused {} as unsupported: {status}",
                        doing.told()
                    ),
                    remediation: "Restore TPM 2.0 support in Windows or reset this server's \
                                  identity explicitly."
                        .to_owned(),
                }
            } else {
                BackendError::Unsupported {
                    detail: format!(
                        "the TPM here makes no P-256 keys, as a TPM 1.2 does not: {status}"
                    ),
                }
            }
        }
        NTE_BAD_KEYSET | NTE_NO_KEY if doing.names_a_key() => BackendError::Permanent {
            cause: PermanentLossCause::KeyErased,
            detail: format!("this PC's TPM no longer keeps the P-256 key (CNG answered {status})"),
        },
        TPM_20_E_INTEGRITY if doing.names_a_key() => BackendError::Permanent {
            cause: PermanentLossCause::HardwareRefusal,
            detail: format!(
                "this PC's TPM permanently refused the P-256 key (CNG answered {status})"
            ),
        },
        ERROR_NO_SUCH_LOGON_SESSION => BackendError::Blocked {
            cause: CustodyBlockCause::NetworkLogon,
            detail: format!("a network logon cannot reach the TPM: {status}"),
            remediation: HardwareCause::WindowsNetworkLogon.remediation().to_owned(),
        },
        NTE_SILENT_CONTEXT => BackendError::Blocked {
            cause: CustodyBlockCause::InteractivePromptRequired,
            detail: format!("Windows asks to show a prompt before using the TPM: {status}"),
            remediation: HardwareCause::WindowsSilentContext.remediation().to_owned(),
        },
        TPM_20_E_LOCKOUT => BackendError::Blocked {
            cause: CustodyBlockCause::TpmLockout,
            detail: format!(
                "the TPM has locked itself out after too many failed authorizations: {status}"
            ),
            remediation: HardwareCause::TpmLockout.remediation().to_owned(),
        },
        TPM_20_E_RETRY | TPM_20_E_TESTING | TPM_20_E_OBJECT_MEMORY => BackendError::Blocked {
            cause: CustodyBlockCause::Busy,
            detail: format!(
                "the TPM stayed busy while asked to {}: {status}",
                doing.told()
            ),
            remediation: HardwareCause::TpmBusy.remediation().to_owned(),
        },
        NTE_PERM | E_ACCESSDENIED => BackendError::Blocked {
            cause: CustodyBlockCause::PermissionDenied,
            detail: format!(
                "access to the TPM was denied while asked to {}: {status}",
                doing.told()
            ),
            remediation: "Check this user's TPM access permissions and try again.".to_owned(),
        },
        _ => BackendError::Blocked {
            cause: CustodyBlockCause::Transient,
            detail: format!(
                "the TPM 2.0 could not {}: CNG answered {status}",
                doing.told()
            ),
            remediation: "Try again shortly.".to_owned(),
        },
    }
}

/// Converts a Windows Software KSP CNG status during probe into a blocked
/// [`CapabilityProbeResult`]. Callers MUST check [`is_ksp_ml_dsa_unsupported`]
/// first when deciding whether to descend to DPAPI.
#[cfg_attr(not(test), allow(dead_code))]
fn ksp_probe_error(status: SecurityStatus, doing: KspDoing) -> CapabilityProbeResult {
    match status {
        ERROR_NO_SUCH_LOGON_SESSION => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::NetworkLogon,
            detail: format!(
                "a network logon cannot use the Windows Software Key Storage Provider: {status}"
            ),
            remediation: "Sign in at this PC, or over SSH with a password, and try again."
                .to_owned(),
        },
        NTE_SILENT_CONTEXT => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::InteractivePromptRequired,
            detail: format!(
                "the Windows Software Key Storage Provider requires an interactive prompt: \
                 {status}"
            ),
            remediation: "Run Shaman from a session that can show a prompt once, and try again."
                .to_owned(),
        },
        NTE_BAD_KEY_STATE => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::StoreLocked,
            detail: format!(
                "the Windows Software Key Storage Provider could not unlock user key storage: \
                 {status}"
            ),
            remediation: "Sign in at this PC so Windows can unlock your user key storage, and try \
                          again."
                .to_owned(),
        },
        NTE_PERM | E_ACCESSDENIED => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::PermissionDenied,
            detail: format!(
                "access to the Windows Software Key Storage Provider was denied while asked to \
                 {}: {status}",
                doing.told()
            ),
            remediation: "Check permissions on this user's Windows key storage and try again."
                .to_owned(),
        },
        _ => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::UnknownSupport,
            detail: format!(
                "the Windows Software Key Storage Provider could not {}: CNG answered {status}",
                doing.told()
            ),
            remediation: "Check Windows cryptographic services and try again.".to_owned(),
        },
    }
}

/// Converts a Windows Software KSP CNG status during create/open/delete into a
/// [`BackendError`] using structured error codes alone.
#[cfg_attr(not(test), allow(dead_code))]
fn ksp_backend_error(status: SecurityStatus, doing: KspDoing) -> BackendError {
    match status {
        NTE_BAD_KEYSET | NTE_NO_KEY if doing.names_a_key() => BackendError::Permanent {
            cause: PermanentLossCause::KeyErased,
            detail: format!(
                "the Windows Software Key Storage Provider no longer keeps the ML-DSA key \
                 (CNG answered {status})"
            ),
        },
        NTE_BAD_DATA | NTE_BAD_KEY if doing.names_a_key() => BackendError::Permanent {
            cause: PermanentLossCause::CorruptMaterial,
            detail: format!(
                "the ML-DSA key in the Windows Software Key Storage Provider is corrupt \
                 (CNG answered {status})"
            ),
        },
        NTE_BAD_TYPE if doing == KspDoing::ExportKey => BackendError::Permanent {
            cause: PermanentLossCause::AlgorithmMismatch,
            detail: format!(
                "the stored key in the Windows Software Key Storage Provider is not an ML-DSA \
                 key (CNG answered {status})"
            ),
        },
        NTE_NOT_SUPPORTED | NTE_BAD_ALGID => BackendError::Blocked {
            cause: CustodyBlockCause::OsSupportLost,
            detail: format!(
                "the Windows Software Key Storage Provider no longer supports ML-DSA while asked \
                 to {}: {status}",
                doing.told()
            ),
            remediation: "Update or restore Windows ML-DSA support, or reset this server's \
                          identity explicitly."
                .to_owned(),
        },
        ERROR_NO_SUCH_LOGON_SESSION => BackendError::Blocked {
            cause: CustodyBlockCause::NetworkLogon,
            detail: format!(
                "a network logon cannot use the Windows Software Key Storage Provider: {status}"
            ),
            remediation: "Sign in at this PC, or over SSH with a password, and try again."
                .to_owned(),
        },
        NTE_SILENT_CONTEXT => BackendError::Blocked {
            cause: CustodyBlockCause::InteractivePromptRequired,
            detail: format!(
                "the Windows Software Key Storage Provider requires an interactive prompt: \
                 {status}"
            ),
            remediation: "Run Shaman from a session that can show a prompt once, and try again."
                .to_owned(),
        },
        NTE_BAD_KEY_STATE => BackendError::Blocked {
            cause: CustodyBlockCause::StoreLocked,
            detail: format!(
                "the Windows Software Key Storage Provider could not unlock user key storage: \
                 {status}"
            ),
            remediation: "Sign in at this PC so Windows can unlock your user key storage, and try \
                          again."
                .to_owned(),
        },
        NTE_PERM | E_ACCESSDENIED => BackendError::Blocked {
            cause: CustodyBlockCause::PermissionDenied,
            detail: format!(
                "access to the Windows Software Key Storage Provider was denied while asked to \
                 {}: {status}",
                doing.told()
            ),
            remediation: "Check permissions on this user's Windows key storage and try again."
                .to_owned(),
        },
        _ => BackendError::Blocked {
            cause: CustodyBlockCause::Transient,
            detail: format!(
                "the Windows Software Key Storage Provider could not {}: CNG answered {status}",
                doing.told()
            ),
            remediation: "Try again shortly.".to_owned(),
        },
    }
}

/// Converts a Windows DPAPI Win32 error during probe into a blocked
/// [`CapabilityProbeResult`] using structured error codes alone.
#[cfg_attr(not(test), allow(dead_code))]
fn dpapi_probe_error(error: Win32Error, doing: DpapiDoing) -> CapabilityProbeResult {
    match error {
        WIN32_ERROR_NO_SUCH_LOGON_SESSION
        | WIN32_HRESULT_NO_SUCH_LOGON_SESSION
        | WIN32_ERROR_NOT_LOGGED_ON
        | WIN32_ERROR_LOGON_FAILURE => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::NetworkLogon,
            detail: format!("this logon session cannot {} ({error})", doing.told()),
            remediation: "Sign in at this PC, or over SSH with a password, so Windows DPAPI can \
                          access your user credentials, and try again."
                .to_owned(),
        },
        WIN32_NTE_SILENT_CONTEXT => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::InteractivePromptRequired,
            detail: format!("Windows DPAPI requires an interactive prompt ({error})"),
            remediation: "Run Shaman from an interactive Windows session and try again.".to_owned(),
        },
        WIN32_NTE_BAD_KEY_STATE => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::StoreLocked,
            detail: format!("Windows DPAPI user credentials are locked or unavailable ({error})"),
            remediation: "Sign in at this PC so Windows can unlock your DPAPI credentials, and \
                          try again."
                .to_owned(),
        },
        WIN32_ERROR_ACCESS_DENIED | WIN32_HRESULT_ACCESS_DENIED => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::PermissionDenied,
            detail: format!(
                "access to Windows DPAPI was denied while asked to {} ({error})",
                doing.told()
            ),
            remediation: "Check this user's Windows profile permissions and try again.".to_owned(),
        },
        _ => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::UnknownSupport,
            detail: format!("Windows DPAPI could not {} ({error})", doing.told()),
            remediation: "Check this Windows user's DPAPI profile and try again.".to_owned(),
        },
    }
}

/// Converts a Windows DPAPI Win32 error during create/open into a
/// [`BackendError`] using structured error codes alone.
#[cfg_attr(not(test), allow(dead_code))]
fn dpapi_backend_error(error: Win32Error, doing: DpapiDoing) -> BackendError {
    match error {
        WIN32_ERROR_INVALID_DATA
        | WIN32_HRESULT_INVALID_DATA
        | WIN32_NTE_BAD_DATA
        | WIN32_ERROR_DECRYPTION_FAILED
        | WIN32_CRYPT_E_ASN1_EOD
        | WIN32_CRYPT_E_ASN1_CORRUPT
        | WIN32_CRYPT_E_ASN1_BADTAG
            if doing == DpapiDoing::UnprotectExisting =>
        {
            BackendError::Permanent {
                cause: PermanentLossCause::CorruptMaterial,
                detail: format!(
                    "Windows DPAPI rejected the saved ML-DSA seed blob as corrupt or undecryptable \
                     ({error})"
                ),
            }
        }
        WIN32_ERROR_NO_SUCH_LOGON_SESSION
        | WIN32_HRESULT_NO_SUCH_LOGON_SESSION
        | WIN32_ERROR_NOT_LOGGED_ON
        | WIN32_ERROR_LOGON_FAILURE => BackendError::Blocked {
            cause: CustodyBlockCause::NetworkLogon,
            detail: format!("this logon session cannot {} ({error})", doing.told()),
            remediation: "Sign in at this PC, or over SSH with a password, so Windows DPAPI can \
                          access your user credentials, and try again."
                .to_owned(),
        },
        WIN32_NTE_SILENT_CONTEXT => BackendError::Blocked {
            cause: CustodyBlockCause::InteractivePromptRequired,
            detail: format!("Windows DPAPI requires an interactive prompt ({error})"),
            remediation: "Run Shaman from an interactive Windows session and try again.".to_owned(),
        },
        WIN32_NTE_BAD_KEY_STATE => BackendError::Blocked {
            cause: CustodyBlockCause::StoreLocked,
            detail: format!("Windows DPAPI user credentials are locked or unavailable ({error})"),
            remediation: "Sign in at this PC so Windows can unlock your DPAPI credentials, and \
                          try again."
                .to_owned(),
        },
        WIN32_ERROR_ACCESS_DENIED | WIN32_HRESULT_ACCESS_DENIED => BackendError::Blocked {
            cause: CustodyBlockCause::PermissionDenied,
            detail: format!(
                "access to Windows DPAPI was denied while asked to {} ({error})",
                doing.told()
            ),
            remediation: "Check this user's Windows profile permissions and try again.".to_owned(),
        },
        _ => BackendError::Blocked {
            cause: CustodyBlockCause::Transient,
            detail: format!("Windows DPAPI could not {} ({error})", doing.told()),
            remediation: "Try again shortly.".to_owned(),
        },
    }
}

/// Checks cooperative cancellation and the shared 10-second probe budget.
#[cfg_attr(not(test), allow(dead_code))]
fn check_probe_tick(ctx: &mut ProbeStepContext<'_>) -> Result<(), CapabilityProbeResult> {
    match ctx.tick() {
        ProbeStepTick::Continue { .. } => Ok(()),
        ProbeStepTick::TimedOut => Err(CapabilityProbeResult::TimedOut {
            detail: "probe exceeded the 10-second total budget".to_owned(),
        }),
        ProbeStepTick::Cancelled => Err(CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::Transient,
            detail: "probe cancelled".to_owned(),
            remediation: "Try again.".to_owned(),
        }),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
impl<N: NCrypt> ProviderHandle<N> {
    /// Opens the current-user Microsoft Software Key Storage Provider.
    fn open_software_ksp(ncrypt: &'static N) -> Result<Self, SecurityStatus> {
        Self::open_named(ncrypt, SOFTWARE_KSP_PROVIDER)
    }

    /// Checks whether the provider supports `ML-DSA`.
    fn supports_ml_dsa(&self) -> Result<(), SecurityStatus> {
        self.0
            .ncrypt
            .is_alg_supported(self.0.raw, &Wide::new(ML_DSA_ALGORITHM), 0)
    }
}

#[cfg_attr(not(test), allow(dead_code))]
impl<N: NCrypt> KeyHandle<N> {
    /// Sets a key property silently, falling back to `fallback_flags` if the
    /// provider refuses `NCRYPT_SILENT_FLAG` (`NTE_BAD_FLAGS`).
    fn set_property_silent(
        &self,
        property: &str,
        value: &[u8],
        base_flags: u32,
    ) -> Result<(), SecurityStatus> {
        let prop = Wide::new(property);
        match self
            .0
            .ncrypt
            .set_property(self.0.raw, &prop, value, base_flags | NCRYPT_SILENT_FLAG)
        {
            Err(NTE_BAD_FLAGS) => self
                .0
                .ncrypt
                .set_property(self.0.raw, &prop, value, base_flags),
            result => result,
        }
    }

    /// Configures an unfinalized ML-DSA key handle for `param_set` and
    /// explicitly marks it non-exportable (`Export Policy = 0`, never setting
    /// `NCRYPT_ALLOW_EXPORT_FLAG`).
    fn configure_mldsa(
        &self,
        param_set: MlDsaParamSet,
        persisted: bool,
    ) -> Result<(), (KspDoing, SecurityStatus)> {
        let param_bytes = Wide::new(param_set.cng_name()).as_le_bytes();
        self.set_property_silent(PARAMETER_SET_NAME_PROPERTY, &param_bytes, 0)
            .map_err(|status| (KspDoing::SetParameterSet, status))?;
        let export_policy = 0u32.to_le_bytes();
        let policy_flags = if persisted { NCRYPT_PERSIST_FLAG } else { 0 };
        self.set_property_silent(EXPORT_POLICY_PROPERTY, &export_policy, policy_flags)
            .map_err(|status| (KspDoing::SetExportPolicy, status))?;
        Ok(())
    }

    /// Exports a finalized P-256 public key with raw CNG status preserved.
    fn export_p256_blob(&self) -> Result<Vec<u8>, SecurityStatus> {
        let blob_type = Wide::new(ECC_PUBLIC_BLOB);
        let ncrypt = self.0.ncrypt;
        let length = ncrypt.export_key(self.0.raw, &blob_type, None, NCRYPT_SILENT_FLAG)?;
        let mut blob = vec![0u8; length];
        let written =
            ncrypt.export_key(self.0.raw, &blob_type, Some(&mut blob), NCRYPT_SILENT_FLAG)?;
        blob.truncate(written);
        Ok(blob)
    }

    /// Exports a finalized ML-DSA public key as `PQDSAPUBLICBLOB`.
    fn export_mldsa_blob(&self) -> Result<Vec<u8>, SecurityStatus> {
        let blob_type = Wide::new(PQDSA_PUBLIC_BLOB);
        let ncrypt = self.0.ncrypt;
        let length = ncrypt.export_key(self.0.raw, &blob_type, None, NCRYPT_SILENT_FLAG)?;
        let mut blob = vec![0u8; length];
        let written =
            ncrypt.export_key(self.0.raw, &blob_type, Some(&mut blob), NCRYPT_SILENT_FLAG)?;
        blob.truncate(written);
        Ok(blob)
    }

    /// Signs `message` with pure ML-DSA and optional FIPS 204 `context` using
    /// `NCRYPT_SILENT_FLAG` (and `NCRYPT_PAD_PQDSA_FLAG` when `context` is
    /// non-empty).
    fn sign_mldsa(
        &self,
        message: &[u8],
        context: &[u8],
        param_set: MlDsaParamSet,
    ) -> Result<Vec<u8>, SecurityStatus> {
        let mut sig = vec![0u8; param_set.signature_len()];
        let written =
            self.0
                .ncrypt
                .sign_pqdsa(self.0.raw, message, context, &mut sig, NCRYPT_SILENT_FLAG)?;
        sig.truncate(written);
        Ok(sig)
    }
}

/// Converts a P-256 public key blob exported from the Platform Crypto Provider
/// into `(spki_der, P256PublicKey)` with structured permanent/corrupt errors.
#[cfg_attr(not(test), allow(dead_code))]
fn parse_p256_public_key_blob(blob: &[u8]) -> Result<([u8; 91], P256PublicKey), BackendError> {
    let spki = spki_from_ecc_public_blob(blob).map_err(|err| BackendError::Permanent {
        cause: PermanentLossCause::CorruptMaterial,
        detail: format!("{err:#}"),
    })?;
    let key = P256PublicKey::from_spki_der(&spki).map_err(|err| BackendError::Permanent {
        cause: PermanentLossCause::CorruptMaterial,
        detail: format!("the TPM 2.0 gave an invalid P-256 point: {err}"),
    })?;
    Ok((spki, key))
}

/// Opens an existing TPM P-256 key named `name` for PQ hybrid custody.
#[cfg_attr(not(test), allow(dead_code))]
fn open_pcp_p256_for_pq<N: NCrypt>(
    ncrypt: &'static N,
    name: &str,
) -> Result<(OpenedKey<N>, [u8; 91], P256PublicKey), BackendError> {
    let provider = ProviderHandle::open(ncrypt)
        .map_err(|status| pcp_backend_error(status, Doing::OpenProvider))?;
    let key = provider
        .open_key(name)
        .map_err(|status| pcp_backend_error(status, Doing::OpenKey))?;
    let blob = key
        .export_p256_blob()
        .map_err(|status| pcp_backend_error(status, Doing::ExportKey))?;
    let (spki, public_key) = parse_p256_public_key_blob(&blob)?;
    Ok((
        OpenedKey {
            key,
            _provider: provider,
        },
        spki,
        public_key,
    ))
}

/// Creates a persisted current-user TPM P-256 key named `name` for PQ hybrid
/// custody, cleaning up any partially created key on failure.
#[cfg_attr(not(test), allow(dead_code))]
fn create_pcp_p256_for_pq<N: NCrypt>(
    ncrypt: &'static N,
    name: &str,
) -> Result<(OpenedKey<N>, [u8; 91], P256PublicKey), BackendError> {
    let provider = ProviderHandle::open(ncrypt)
        .map_err(|status| pcp_backend_error(status, Doing::OpenProvider))?;
    let key = provider
        .create_key(name)
        .map_err(|status| pcp_backend_error(status, Doing::MakeKey))?;
    let made = key
        .finalize()
        .map_err(|status| pcp_backend_error(status, Doing::MakeKey))
        .and_then(|()| {
            let blob = key
                .export_p256_blob()
                .map_err(|status| pcp_backend_error(status, Doing::ExportKey))?;
            parse_p256_public_key_blob(&blob)
        });
    match made {
        Ok((spki, public_key)) => Ok((
            OpenedKey {
                key,
                _provider: provider,
            },
            spki,
            public_key,
        )),
        Err(refused) => {
            if let Err(left) = key.delete() {
                tracing::info!(
                    "a TPM 2.0 key made but never used may be left, as {name}: CNG answered {left}"
                );
            }
            Err(refused)
        }
    }
}

/// Result of attempting to create a non-exportable current-user ML-DSA key in
/// the Microsoft Software Key Storage Provider.
#[cfg_attr(not(test), allow(dead_code))]
enum KspCreateOutcome<N: NCrypt> {
    Created {
        opened: OpenedKey<N>,
        public_key: Vec<u8>,
    },
    ConfirmedUnsupported,
}

/// Attempts to create a non-exportable current-user ML-DSA key in the
/// Microsoft Software Key Storage Provider. Returns
/// [`KspCreateOutcome::ConfirmedUnsupported`] ONLY on confirmed lack of ML-DSA
/// support (`NTE_NOT_SUPPORTED` / `NTE_BAD_ALGID`); locks, permissions, and
/// ambiguous errors fail closed without descending to DPAPI.
#[cfg_attr(not(test), allow(dead_code))]
fn try_create_ksp_mldsa<N: NCrypt>(
    ncrypt: &'static N,
    name: &str,
    param_set: MlDsaParamSet,
) -> Result<KspCreateOutcome<N>, BackendError> {
    let provider = ProviderHandle::open_software_ksp(ncrypt)
        .map_err(|status| ksp_backend_error(status, KspDoing::OpenProvider))?;
    if let Err(status) = provider.supports_ml_dsa() {
        if is_ksp_ml_dsa_unsupported(status, KspDoing::ProbeMlDsa) {
            return Ok(KspCreateOutcome::ConfirmedUnsupported);
        }
        return Err(ksp_backend_error(status, KspDoing::ProbeMlDsa));
    }

    let key = match provider.create_algorithm_key(ML_DSA_ALGORITHM, Some(name)) {
        Ok(key) => key,
        Err(status) if is_ksp_ml_dsa_unsupported(status, KspDoing::MakeKey) => {
            return Ok(KspCreateOutcome::ConfirmedUnsupported);
        }
        Err(status) => return Err(ksp_backend_error(status, KspDoing::MakeKey)),
    };

    if let Err((doing, status)) = key.configure_mldsa(param_set, true) {
        let _ = key.delete();
        if is_ksp_ml_dsa_unsupported(status, doing) {
            return Ok(KspCreateOutcome::ConfirmedUnsupported);
        }
        return Err(ksp_backend_error(status, doing));
    }

    if let Err(status) = key.finalize() {
        if let Err(left) = key.delete() {
            tracing::info!(
                "a Software KSP ML-DSA key made but never used may be left, as {name}: CNG \
                 answered {left}"
            );
        }
        if is_ksp_ml_dsa_unsupported(status, KspDoing::FinalizeKey) {
            return Ok(KspCreateOutcome::ConfirmedUnsupported);
        }
        return Err(ksp_backend_error(status, KspDoing::FinalizeKey));
    }

    let blob = match key.export_mldsa_blob() {
        Ok(blob) => blob,
        Err(status) => {
            if let Err(left) = key.delete() {
                tracing::info!(
                    "a Software KSP ML-DSA key whose public key could not be exported may be left, \
                     as {name}: CNG answered {left}"
                );
            }
            return Err(ksp_backend_error(status, KspDoing::ExportKey));
        }
    };

    let public_key = match parse_mldsa_public_blob(&blob, param_set) {
        Ok(pk) => pk,
        Err(err) => {
            if let Err(left) = key.delete() {
                tracing::info!(
                    "a Software KSP ML-DSA key with an invalid public key blob may be left, as \
                     {name}: CNG answered {left}"
                );
            }
            return Err(match err {
                PqdsaBlobError::AlgorithmMismatch(detail) => BackendError::Permanent {
                    cause: PermanentLossCause::AlgorithmMismatch,
                    detail,
                },
                PqdsaBlobError::Corrupt(detail) => BackendError::Permanent {
                    cause: PermanentLossCause::CorruptMaterial,
                    detail,
                },
            });
        }
    };

    // Exercise the signing path with a fresh local challenge (matching
    // `probe_ksp_ephemeral`: `COMPOSITE_LABEL` for hybrid ML-DSA-65, empty
    // context for standalone ML-DSA-87) before accepting the key so a KSP
    // that creates/exports ML-DSA keys but rejects `NCryptSignHash` cleanly
    // deletes the unused key and descends to DPAPI.
    let mut challenge = [0u8; 32];
    if ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut challenge).is_err() {
        if let Err(left) = key.delete() {
            tracing::info!(
                "a Software KSP ML-DSA key that could not be self-checked may be left, as {name}: \
                 CNG answered {left}"
            );
        }
        return Err(BackendError::Blocked {
            cause: CustodyBlockCause::Transient,
            detail: "operating system random source failed during Software KSP key creation"
                .to_owned(),
            remediation: "Check the operating system random source and try again.".to_owned(),
        });
    }
    let sign_result = match param_set {
        MlDsaParamSet::MlDsa65 => {
            let m_prime = composite_message_representative(&challenge);
            key.sign_mldsa(&m_prime, COMPOSITE_LABEL, MlDsaParamSet::MlDsa65)
        }
        MlDsaParamSet::MlDsa87 => key.sign_mldsa(&challenge, b"", MlDsaParamSet::MlDsa87),
    };
    let sig = match sign_result {
        Ok(sig) => sig,
        Err(status) => {
            if let Err(left) = key.delete() {
                tracing::info!(
                    "a Software KSP ML-DSA key that could not sign may be left, as {name}: CNG \
                     answered {left}"
                );
            }
            if is_ksp_ml_dsa_unsupported(status, KspDoing::Sign) {
                return Ok(KspCreateOutcome::ConfirmedUnsupported);
            }
            return Err(ksp_backend_error(status, KspDoing::Sign));
        }
    };
    if sig.len() != param_set.signature_len() {
        if let Err(left) = key.delete() {
            tracing::info!(
                "a Software KSP ML-DSA key with an unexpected signature length may be left, as \
                 {name}: CNG answered {left}"
            );
        }
        return Err(BackendError::Blocked {
            cause: CustodyBlockCause::Transient,
            detail: format!(
                "the Windows Software Key Storage Provider gave an {} signature of {} bytes, \
                 expected {}",
                param_set.display_name(),
                sig.len(),
                param_set.signature_len()
            ),
            remediation: "Check Windows cryptographic services and try again.".to_owned(),
        });
    }
    if param_set == MlDsaParamSet::MlDsa87 {
        let pk87: [u8; ML_DSA_87_PUBLIC_KEY_LEN] = public_key
            .as_slice()
            .try_into()
            .expect("validated 2592-byte ML-DSA-87 key");
        if let Err(err) = CanonicalIdentity::software_ml_dsa_87(&pk87).verify(&challenge, &sig) {
            if let Err(left) = key.delete() {
                tracing::info!(
                    "a Software KSP ML-DSA-87 key whose creation signature failed verification \
                     may be left, as {name}: CNG answered {left}"
                );
            }
            return Err(BackendError::Blocked {
                cause: CustodyBlockCause::Transient,
                detail: format!(
                    "new Windows Software Key Storage Provider ML-DSA-87 key failed signing \
                     self-check: {err}"
                ),
                remediation: "Check Windows cryptographic services and try again.".to_owned(),
            });
        }
    }

    Ok(KspCreateOutcome::Created {
        opened: OpenedKey {
            key,
            _provider: provider,
        },
        public_key,
    })
}

/// Opens an existing non-exportable ML-DSA key in the Microsoft Software Key
/// Storage Provider and validates its exported public key matches `param_set`.
#[cfg_attr(not(test), allow(dead_code))]
fn open_ksp_mldsa<N: NCrypt>(
    ncrypt: &'static N,
    name: &str,
    param_set: MlDsaParamSet,
) -> Result<(OpenedKey<N>, Vec<u8>), BackendError> {
    let provider = ProviderHandle::open_software_ksp(ncrypt)
        .map_err(|status| ksp_backend_error(status, KspDoing::OpenProvider))?;
    provider
        .supports_ml_dsa()
        .map_err(|status| ksp_backend_error(status, KspDoing::ProbeMlDsa))?;
    let key = provider
        .open_key(name)
        .map_err(|status| ksp_backend_error(status, KspDoing::OpenKey))?;
    let blob = key
        .export_mldsa_blob()
        .map_err(|status| ksp_backend_error(status, KspDoing::ExportKey))?;
    let public_key = parse_mldsa_public_blob(&blob, param_set).map_err(|err| match err {
        PqdsaBlobError::AlgorithmMismatch(detail) => BackendError::Permanent {
            cause: PermanentLossCause::AlgorithmMismatch,
            detail,
        },
        PqdsaBlobError::Corrupt(detail) => BackendError::Permanent {
            cause: PermanentLossCause::CorruptMaterial,
            detail,
        },
    })?;
    Ok((
        OpenedKey {
            key,
            _provider: provider,
        },
        public_key,
    ))
}

/// Deletes a named key from `provider_name`, treating `NTE_BAD_KEYSET` /
/// `NTE_NO_KEY` as already absent.
#[cfg_attr(not(test), allow(dead_code))]
fn delete_pcp_named<N: NCrypt>(ncrypt: &'static N, name: &str) -> Result<(), BackendError> {
    let provider = ProviderHandle::open(ncrypt)
        .map_err(|status| pcp_backend_error(status, Doing::OpenProvider))?;
    match provider.open_key(name) {
        Ok(key) => key
            .delete()
            .map_err(|status| pcp_backend_error(status, Doing::DeleteKey)),
        Err(NTE_BAD_KEYSET | NTE_NO_KEY) => Ok(()),
        Err(status) => Err(pcp_backend_error(status, Doing::OpenKey)),
    }
}

/// Deletes a named key from the Microsoft Software Key Storage Provider,
/// treating `NTE_BAD_KEYSET` / `NTE_NO_KEY` as already absent.
#[cfg_attr(not(test), allow(dead_code))]
fn delete_ksp_named<N: NCrypt>(ncrypt: &'static N, name: &str) -> Result<(), BackendError> {
    let provider = ProviderHandle::open_software_ksp(ncrypt)
        .map_err(|status| ksp_backend_error(status, KspDoing::OpenProvider))?;
    match provider.open_key(name) {
        Ok(key) => key
            .delete()
            .map_err(|status| ksp_backend_error(status, KspDoing::DeleteKey)),
        Err(NTE_BAD_KEYSET | NTE_NO_KEY) => Ok(()),
        Err(status) => Err(ksp_backend_error(status, KspDoing::OpenKey)),
    }
}

/// Protects a fresh 32-byte FIPS 204 seed under current-user DPAPI and
/// immediately verifies a round-trip unprotect before returning the blob.
#[cfg_attr(not(test), allow(dead_code))]
fn protect_and_verify_dpapi_seed<D: Dpapi>(
    dpapi: &'static D,
    seed: &[u8; ML_DSA_SEED_LEN],
    entropy: &[u8],
    description: &str,
) -> Result<Vec<u8>, BackendError> {
    let protected = dpapi
        .protect(seed.as_slice(), entropy, &Wide::new(description))
        .map_err(|err| dpapi_backend_error(err, DpapiDoing::Protect))?;
    let round_tripped = dpapi
        .unprotect(&protected, entropy)
        .map_err(|err| dpapi_backend_error(err, DpapiDoing::Protect))?;
    if !bool::from(round_tripped.as_slice().ct_eq(seed.as_slice())) {
        return Err(BackendError::Blocked {
            cause: CustodyBlockCause::Transient,
            detail: "Windows DPAPI unprotected different seed bytes than were just protected"
                .to_owned(),
            remediation: "Check this Windows user's DPAPI profile and try again.".to_owned(),
        });
    }
    Ok(protected)
}

/// Unprotects an existing DPAPI-protected 32-byte FIPS 204 seed, validating
/// its exact length and zeroizing the temporary buffer on drop.
#[cfg_attr(not(test), allow(dead_code))]
fn unprotect_existing_dpapi_seed<D: Dpapi>(
    dpapi: &'static D,
    protected: &[u8],
    entropy: &[u8],
) -> Result<Zeroizing<[u8; ML_DSA_SEED_LEN]>, BackendError> {
    if protected.is_empty() {
        return Err(BackendError::Permanent {
            cause: PermanentLossCause::CorruptMaterial,
            detail: "saved DPAPI protected ML-DSA seed blob is empty".to_owned(),
        });
    }
    let plaintext = dpapi
        .unprotect(protected, entropy)
        .map_err(|err| dpapi_backend_error(err, DpapiDoing::UnprotectExisting))?;
    let seed: [u8; ML_DSA_SEED_LEN] =
        plaintext
            .as_slice()
            .try_into()
            .map_err(|_| BackendError::Permanent {
                cause: PermanentLossCause::CorruptMaterial,
                detail: format!(
                    "Windows DPAPI unprotected {} bytes for the ML-DSA seed, expected \
                 {ML_DSA_SEED_LEN}",
                    plaintext.len()
                ),
            })?;
    Ok(Zeroizing::new(seed))
}

/// Converts a CNG signing status from the Software KSP into a [`JobFailure`].
#[cfg_attr(not(test), allow(dead_code))]
fn ksp_sign_job_failure(status: SecurityStatus) -> JobFailure {
    match status {
        NTE_INVALID_HANDLE => JobFailure::HandleLost(format!("CNG answered {status}")),
        NTE_BAD_KEYSET | NTE_NO_KEY => JobFailure::Permanent(format!(
            "the Windows Software Key Storage Provider no longer keeps the ML-DSA key \
             (CNG answered {status})"
        )),
        NTE_BAD_DATA | NTE_BAD_KEY => JobFailure::Permanent(format!(
            "the ML-DSA key in the Windows Software Key Storage Provider is corrupt \
             (CNG answered {status})"
        )),
        _ => JobFailure::Transient(ksp_backend_error(status, KspDoing::Sign).to_string()),
    }
}

/// The ML-DSA-65 half of a loaded Windows hybrid identity on its dedicated
/// signing thread.
#[cfg_attr(not(test), allow(dead_code))]
enum WindowsHybridMlDsa65<N: NCrypt> {
    /// Non-exportable current-user ML-DSA-65 key kept in Microsoft Software KSP.
    SoftwareKsp {
        opened: OpenedKey<N>,
        name: String,
        public_key: Box<[u8; ML_DSA_65_PUBLIC_KEY_LEN]>,
    },
    /// Once-unprotected DPAPI ML-DSA-65 seed kept in memory until disposal.
    DpapiSoftware(Box<SoftwareMlDsa65Signer>),
}

/// Single-job dedicated-thread signing state for a loaded Windows hybrid
/// identity (ADR-0116, #1135): owns the TPM P-256 CNG handle alongside either
/// the Software KSP ML-DSA-65 CNG handle or the once-unprotected DPAPI
/// [`SoftwareMlDsa65Signer`], executing both halves as one job under one
/// deadline.
#[cfg_attr(not(test), allow(dead_code))]
struct WindowsHybridJob<N: NCrypt> {
    ncrypt: &'static N,
    p256_opened: OpenedKey<N>,
    p256_name: String,
    p256_spki: [u8; 91],
    ml_dsa_65: WindowsHybridMlDsa65<N>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl<N: NCrypt> HardwareSigningJob for WindowsHybridJob<N> {
    fn sign_attempt(
        &mut self,
        message: &[u8],
        guard: &AttemptGuard,
    ) -> Result<Vec<u8>, JobFailure> {
        guard.check()?;
        let m_prime = composite_message_representative(message);
        // Sign with the TPM P-256 key first so busy/handle-lost/permanent TPM
        // errors surface before running the ML-DSA-65 half.
        let ecdsa_der = self
            .p256_opened
            .key
            .sign(&m_prime)
            .map_err(|failure| match failure {
                HandleFailure::Busy(why) => JobFailure::Busy(format!("{why:#}")),
                HandleFailure::HandleLost(why) => JobFailure::HandleLost(format!("{why:#}")),
                HandleFailure::Failed(HardwareError::PermanentRefusal(reason)) => {
                    JobFailure::Permanent(reason.told().to_owned())
                }
                HandleFailure::Failed(other) => JobFailure::Transient(other.to_string()),
            })?;

        guard.check()?;
        let mldsa_sig = match &self.ml_dsa_65 {
            WindowsHybridMlDsa65::SoftwareKsp { opened, .. } => {
                let sig = opened
                    .key
                    .sign_mldsa(&m_prime, COMPOSITE_LABEL, MlDsaParamSet::MlDsa65)
                    .map_err(ksp_sign_job_failure)?;
                if sig.len() != ML_DSA_65_SIGNATURE_LEN {
                    return Err(JobFailure::Transient(format!(
                        "the Windows Software Key Storage Provider gave an ML-DSA-65 signature of \
                         {} bytes, expected {ML_DSA_65_SIGNATURE_LEN}",
                        sig.len()
                    )));
                }
                sig
            }
            WindowsHybridMlDsa65::DpapiSoftware(signer) => signer
                .sign_with_context(&m_prime, COMPOSITE_LABEL)
                .map(|sig| sig.to_vec())
                .map_err(JobFailure::from)?,
        };

        let mut combined = Vec::with_capacity(mldsa_sig.len() + ecdsa_der.len());
        combined.extend_from_slice(&mldsa_sig);
        combined.extend_from_slice(&ecdsa_der);
        Ok(combined)
    }

    fn reopen(&mut self) -> Result<(), JobFailure> {
        let (reopened_p256, spki, _) =
            open_pcp_p256_for_pq(self.ncrypt, &self.p256_name).map_err(|err| match err {
                BackendError::Permanent { detail, .. } => JobFailure::Permanent(detail),
                other => JobFailure::Transient(other.to_string()),
            })?;
        if spki != self.p256_spki {
            return Err(JobFailure::Permanent(
                PermanentLossReason::FingerprintMismatch.told().to_owned(),
            ));
        }
        self.p256_opened = reopened_p256;

        if let WindowsHybridMlDsa65::SoftwareKsp {
            opened,
            name,
            public_key,
        } = &mut self.ml_dsa_65
        {
            let (reopened_ksp, ksp_pk) = open_ksp_mldsa(self.ncrypt, name, MlDsaParamSet::MlDsa65)
                .map_err(|err| match err {
                    BackendError::Permanent { detail, .. } => JobFailure::Permanent(detail),
                    other => JobFailure::Transient(other.to_string()),
                })?;
            if ksp_pk.as_slice() != public_key.as_slice() {
                return Err(JobFailure::Permanent(
                    "the key the Windows Software Key Storage Provider keeps is not this server's"
                        .to_owned(),
                ));
            }
            *opened = reopened_ksp;
        }
        Ok(())
    }
}

/// Dedicated-thread signing state for a standalone non-exportable ML-DSA-87
/// key in the Microsoft Software Key Storage Provider.
#[cfg_attr(not(test), allow(dead_code))]
struct WindowsKspMlDsa87Job<N: NCrypt> {
    ncrypt: &'static N,
    opened: OpenedKey<N>,
    name: String,
    public_key: [u8; ML_DSA_87_PUBLIC_KEY_LEN],
}

#[cfg_attr(not(test), allow(dead_code))]
impl<N: NCrypt> HardwareSigningJob for WindowsKspMlDsa87Job<N> {
    fn sign_attempt(
        &mut self,
        message: &[u8],
        guard: &AttemptGuard,
    ) -> Result<Vec<u8>, JobFailure> {
        guard.check()?;
        let sig = self
            .opened
            .key
            .sign_mldsa(message, b"", MlDsaParamSet::MlDsa87)
            .map_err(ksp_sign_job_failure)?;
        if sig.len() != ML_DSA_87_SIGNATURE_LEN {
            return Err(JobFailure::Transient(format!(
                "the Windows Software Key Storage Provider gave an ML-DSA-87 signature of {} \
                 bytes, expected {ML_DSA_87_SIGNATURE_LEN}",
                sig.len()
            )));
        }
        Ok(sig)
    }

    fn reopen(&mut self) -> Result<(), JobFailure> {
        let (reopened, pk) = open_ksp_mldsa(self.ncrypt, &self.name, MlDsaParamSet::MlDsa87)
            .map_err(|err| match err {
                BackendError::Permanent { detail, .. } => JobFailure::Permanent(detail),
                other => JobFailure::Transient(other.to_string()),
            })?;
        if pk.as_slice() != self.public_key.as_slice() {
            return Err(JobFailure::Permanent(
                "the key the Windows Software Key Storage Provider keeps is not this server's"
                    .to_owned(),
            ));
        }
        self.opened = reopened;
        Ok(())
    }
}

/// Spawns the dedicated signing scheduler thread for a loaded Windows hybrid
/// identity (either Software KSP or DPAPI ML-DSA-65 paired with TPM P-256).
#[cfg_attr(not(test), allow(dead_code))]
fn spawn_windows_hybrid_signer<N: NCrypt>(
    ncrypt: &'static N,
    p256_opened: OpenedKey<N>,
    p256_name: String,
    p256_spki: [u8; 91],
    p256_public_key: P256PublicKey,
    ml_dsa_65: WindowsHybridMlDsa65<N>,
    signing: HardwareSigning,
) -> Result<PqIdentitySigner, BackendError> {
    let ml_dsa_65_pk = match &ml_dsa_65 {
        WindowsHybridMlDsa65::SoftwareKsp { public_key, .. } => **public_key,
        WindowsHybridMlDsa65::DpapiSoftware(signer) => *signer.public_key_bytes(),
    };
    let identity = CanonicalIdentity::hybrid(&ml_dsa_65_pk, p256_public_key);
    let job = WindowsHybridJob {
        ncrypt,
        p256_opened,
        p256_name,
        p256_spki,
        ml_dsa_65,
    };
    let config = SigningSchedulerConfig::default()
        .with_sign_timeout(signing.sign_timeout)
        .with_busy_backoff(signing.busy_backoff);
    let scheduled = ScheduledSigner::try_spawn_hardware(
        move || Ok((identity, job)),
        config,
        |err| BackendError::Blocked {
            cause: CustodyBlockCause::Transient,
            detail: format!("could not start the Windows hybrid signing thread: {err}"),
            remediation: "Try again shortly.".to_owned(),
        },
    )?;
    Ok(PqIdentitySigner::new(scheduled))
}

/// Spawns the dedicated signing scheduler thread for a standalone Software KSP
/// ML-DSA-87 key.
#[cfg_attr(not(test), allow(dead_code))]
fn spawn_windows_ksp_ml_dsa_87_signer<N: NCrypt>(
    ncrypt: &'static N,
    opened: OpenedKey<N>,
    name: String,
    public_key: [u8; ML_DSA_87_PUBLIC_KEY_LEN],
    signing: HardwareSigning,
) -> Result<PqIdentitySigner, BackendError> {
    let identity = CanonicalIdentity::software_ml_dsa_87(&public_key);
    let job = WindowsKspMlDsa87Job {
        ncrypt,
        opened,
        name,
        public_key,
    };
    let config = SigningSchedulerConfig::default()
        .with_sign_timeout(signing.sign_timeout)
        .with_busy_backoff(signing.busy_backoff);
    let scheduled = ScheduledSigner::try_spawn_hardware(
        move || Ok((identity, job)),
        config,
        |err| BackendError::Blocked {
            cause: CustodyBlockCause::Transient,
            detail: format!("could not start the Windows Software KSP signing thread: {err}"),
            remediation: "Try again shortly.".to_owned(),
        },
    )?;
    Ok(PqIdentitySigner::new(scheduled))
}

/// Outcome of probing Software KSP ML-DSA with an ephemeral key.
#[cfg_attr(not(test), allow(dead_code))]
enum KspProbeOutcome {
    /// Ephemeral key created, finalized, exported, and signed the challenge.
    Signed {
        public_key: Vec<u8>,
        signature: Vec<u8>,
    },
    /// Confirmed lack of ML-DSA support (`NTE_NOT_SUPPORTED` / `NTE_BAD_ALGID`);
    /// caller may descend to DPAPI.
    ConfirmedUnsupported,
    /// Blocked, timed out, or ambiguous; caller MUST NOT descend to DPAPI.
    Stopped(CapabilityProbeResult),
}

/// Probes `Microsoft Software Key Storage Provider` for `param_set` using a
/// temporary ephemeral (`None`-named) non-exportable key, signing `message`
/// with `context` and freeing all handles before returning.
#[cfg_attr(not(test), allow(dead_code))]
fn probe_ksp_ephemeral<N: NCrypt>(
    ncrypt: &'static N,
    param_set: MlDsaParamSet,
    message: &[u8],
    context: &[u8],
    ctx: &mut ProbeStepContext<'_>,
) -> KspProbeOutcome {
    if let Err(stopped) = check_probe_tick(ctx) {
        return KspProbeOutcome::Stopped(stopped);
    }
    let provider = match ProviderHandle::open_software_ksp(ncrypt) {
        Ok(provider) => provider,
        Err(status) => {
            return KspProbeOutcome::Stopped(ksp_probe_error(status, KspDoing::OpenProvider));
        }
    };
    if let Err(status) = provider.supports_ml_dsa() {
        if is_ksp_ml_dsa_unsupported(status, KspDoing::ProbeMlDsa) {
            return KspProbeOutcome::ConfirmedUnsupported;
        }
        return KspProbeOutcome::Stopped(ksp_probe_error(status, KspDoing::ProbeMlDsa));
    }
    if let Err(stopped) = check_probe_tick(ctx) {
        return KspProbeOutcome::Stopped(stopped);
    }

    let key = match provider.create_algorithm_key(ML_DSA_ALGORITHM, None) {
        Ok(key) => key,
        Err(status) if is_ksp_ml_dsa_unsupported(status, KspDoing::MakeKey) => {
            return KspProbeOutcome::ConfirmedUnsupported;
        }
        Err(status) => return KspProbeOutcome::Stopped(ksp_probe_error(status, KspDoing::MakeKey)),
    };
    if let Err((doing, status)) = key.configure_mldsa(param_set, false) {
        if is_ksp_ml_dsa_unsupported(status, doing) {
            return KspProbeOutcome::ConfirmedUnsupported;
        }
        return KspProbeOutcome::Stopped(ksp_probe_error(status, doing));
    }
    if let Err(status) = key.finalize() {
        if is_ksp_ml_dsa_unsupported(status, KspDoing::FinalizeKey) {
            return KspProbeOutcome::ConfirmedUnsupported;
        }
        return KspProbeOutcome::Stopped(ksp_probe_error(status, KspDoing::FinalizeKey));
    }
    if let Err(stopped) = check_probe_tick(ctx) {
        return KspProbeOutcome::Stopped(stopped);
    }

    let blob = match key.export_mldsa_blob() {
        Ok(blob) => blob,
        Err(status) => {
            return KspProbeOutcome::Stopped(ksp_probe_error(status, KspDoing::ExportKey));
        }
    };
    let public_key = match parse_mldsa_public_blob(&blob, param_set) {
        Ok(pk) => pk,
        Err(PqdsaBlobError::AlgorithmMismatch(detail) | PqdsaBlobError::Corrupt(detail)) => {
            return KspProbeOutcome::Stopped(CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail,
                remediation: "Check Windows cryptographic services and try again.".to_owned(),
            });
        }
    };
    if let Err(stopped) = check_probe_tick(ctx) {
        return KspProbeOutcome::Stopped(stopped);
    }

    let signature = match key.sign_mldsa(message, context, param_set) {
        Ok(sig) => sig,
        Err(status) if is_ksp_ml_dsa_unsupported(status, KspDoing::Sign) => {
            return KspProbeOutcome::ConfirmedUnsupported;
        }
        Err(status) => return KspProbeOutcome::Stopped(ksp_probe_error(status, KspDoing::Sign)),
    };
    if signature.len() != param_set.signature_len() {
        return KspProbeOutcome::Stopped(CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::UnknownSupport,
            detail: format!(
                "the Windows Software Key Storage Provider gave an {} signature of {} bytes, \
                 expected {}",
                param_set.display_name(),
                signature.len(),
                param_set.signature_len()
            ),
            remediation: "Check Windows cryptographic services and try again.".to_owned(),
        });
    }
    KspProbeOutcome::Signed {
        public_key,
        signature,
    }
}

/// Windows post-quantum [`IdentityBackend`] implementation (#1135, Spec #1130):
///
/// - Defers native TPM ML-DSA-87 / ML-DSA-65 (`DeferredPlatformSupport`) without
///   touching hardware or requiring TPM ML-DSA support.
/// - Implements Windows hybrid custody (`StorageReference::WindowsHybrid`):
///   current-user TPM P-256 via `Microsoft Platform Crypto Provider` paired with
///   non-exportable current-user ML-DSA-65 in `Microsoft Software Key Storage
///   Provider` where supported, or a current-user DPAPI-protected ML-DSA-65 seed
///   otherwise (never plaintext).
/// - Implements standalone software ML-DSA-87 custody in the same software
///   order (`StorageReference::WindowsSoftwareKsp` ->
///   `StorageReference::WindowsDpapiSeed`), while `IdentityCustody` handles
///   consented owner-only files (`StorageReference::SoftwareFile`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct WindowsIdentityBackend<N: NCrypt, D: Dpapi> {
    ncrypt: &'static N,
    dpapi: &'static D,
    signing: HardwareSigning,
}

#[cfg_attr(not(test), allow(dead_code))]
impl<N: NCrypt, D: Dpapi> WindowsIdentityBackend<N, D> {
    pub(crate) fn new(ncrypt: &'static N, dpapi: &'static D, signing: HardwareSigning) -> Self {
        Self {
            ncrypt,
            dpapi,
            signing,
        }
    }

    /// Probes Windows hybrid custody end-to-end using ephemeral (`None`-named)
    /// CNG keys: TPM P-256 + Software KSP ML-DSA-65 (or DPAPI ML-DSA-65 ONLY on
    /// confirmed lack of Software KSP ML-DSA support), signing and verifying
    /// `ctx.challenge()` across both hybrid components.
    fn probe_hybrid(&self, ctx: &mut ProbeStepContext<'_>) -> CapabilityProbeResult {
        if let Err(stopped) = check_probe_tick(ctx) {
            return stopped;
        }
        let provider = match ProviderHandle::open(self.ncrypt) {
            Ok(provider) => provider,
            Err(status) => return pcp_probe_error(status, Doing::OpenProvider),
        };
        if let Err(status) = provider.supports_p256() {
            return pcp_probe_error(status, Doing::ProbeP256);
        }
        if let Err(stopped) = check_probe_tick(ctx) {
            return stopped;
        }

        // Ephemeral (unnamed) TPM P-256 key so a crash leaves zero persisted keys.
        let p256_key = match provider.create_algorithm_key(ECDSA_P256, None) {
            Ok(key) => key,
            Err(status) => return pcp_probe_error(status, Doing::MakeKey),
        };
        if let Err(status) = p256_key.finalize() {
            return pcp_probe_error(status, Doing::MakeKey);
        }
        if let Err(stopped) = check_probe_tick(ctx) {
            return stopped;
        }
        let p256_blob = match p256_key.export_p256_blob() {
            Ok(blob) => blob,
            Err(status) => return pcp_probe_error(status, Doing::ExportKey),
        };
        let p256_public_key = match parse_p256_public_key_blob(&p256_blob) {
            Ok((_, pk)) => pk,
            Err(err) => {
                return CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::UnknownSupport,
                    detail: format!("the TPM produced an invalid P-256 public key: {err}"),
                    remediation: "Check the TPM in tpm.msc and try again.".to_owned(),
                };
            }
        };

        let m_prime = composite_message_representative(ctx.challenge());
        let ecdsa_der = match self.sign_p256_for_probe(&p256_key, &m_prime, ctx) {
            Ok(der) => der,
            Err(stopped) => return stopped,
        };
        // Release ephemeral TPM handles before probing software storage.
        drop(p256_key);
        drop(provider);

        // Software half order: non-exportable Software KSP first, DPAPI ONLY on
        // confirmed lack of Software KSP ML-DSA support.
        match probe_ksp_ephemeral(
            self.ncrypt,
            MlDsaParamSet::MlDsa65,
            &m_prime,
            COMPOSITE_LABEL,
            ctx,
        ) {
            KspProbeOutcome::Signed {
                public_key,
                signature: mldsa_sig,
            } => {
                let ml_dsa_65_pk: [u8; ML_DSA_65_PUBLIC_KEY_LEN] = public_key
                    .try_into()
                    .expect("validated 1952-byte ML-DSA-65 key");
                let identity = CanonicalIdentity::hybrid(&ml_dsa_65_pk, p256_public_key);
                let mut combined = Vec::with_capacity(mldsa_sig.len() + ecdsa_der.len());
                combined.extend_from_slice(&mldsa_sig);
                combined.extend_from_slice(&ecdsa_der);
                if let Err(err) = identity.verify(ctx.challenge(), &combined) {
                    return CapabilityProbeResult::Blocked {
                        cause: CustodyBlockCause::UnknownSupport,
                        detail: format!(
                            "temporary Windows hybrid challenge verification failed: {err}"
                        ),
                        remediation: "Check the TPM and Windows cryptographic services and try \
                                      again."
                            .to_owned(),
                    };
                }
                CapabilityProbeResult::Available {
                    storage_label: WINDOWS_HYBRID_KSP_LABEL.to_owned(),
                }
            }
            KspProbeOutcome::Stopped(stopped) => stopped,
            KspProbeOutcome::ConfirmedUnsupported => {
                self.probe_hybrid_dpapi_half(p256_public_key, &m_prime, &ecdsa_der, ctx)
            }
        }
    }

    fn sign_p256_for_probe(
        &self,
        p256_key: &KeyHandle<N>,
        m_prime: &[u8],
        ctx: &mut ProbeStepContext<'_>,
    ) -> Result<Vec<u8>, CapabilityProbeResult> {
        const MAX_PROBE_BUSY_ATTEMPTS: usize = 3;
        let mut last_status = TPM_20_E_RETRY;
        for attempt in 0..MAX_PROBE_BUSY_ATTEMPTS {
            let remaining = match ctx.tick() {
                ProbeStepTick::Continue { remaining } => remaining,
                ProbeStepTick::TimedOut => {
                    return Err(CapabilityProbeResult::TimedOut {
                        detail: "probe exceeded the 10-second total budget".to_owned(),
                    });
                }
                ProbeStepTick::Cancelled => {
                    return Err(CapabilityProbeResult::Blocked {
                        cause: CustodyBlockCause::Transient,
                        detail: "probe cancelled".to_owned(),
                        remediation: "Try again.".to_owned(),
                    });
                }
            };
            let digest = ring::digest::digest(&ring::digest::SHA256, m_prime);
            let mut raw_sig = [0u8; 64];
            match self.ncrypt.sign_hash(
                p256_key.0.raw,
                digest.as_ref(),
                &mut raw_sig,
                NCRYPT_SILENT_FLAG,
            ) {
                Ok(64) => {
                    let (r, s) = raw_sig.split_at(32);
                    return ecdsa_der_from_rs(
                        r.try_into().expect("32-byte scalar"),
                        s.try_into().expect("32-byte scalar"),
                    )
                    .map_err(|err| CapabilityProbeResult::Blocked {
                        cause: CustodyBlockCause::UnknownSupport,
                        detail: format!("the TPM produced a malformed P-256 signature: {err:#}"),
                        remediation: "Check the TPM in tpm.msc and try again.".to_owned(),
                    });
                }
                Ok(written) => {
                    return Err(CapabilityProbeResult::Blocked {
                        cause: CustodyBlockCause::UnknownSupport,
                        detail: format!(
                            "the TPM 2.0 gave a signature of {written} bytes, not a P-256 one of \
                             64"
                        ),
                        remediation: "Check the TPM in tpm.msc and try again.".to_owned(),
                    });
                }
                Err(status @ (TPM_20_E_RETRY | TPM_20_E_TESTING | TPM_20_E_OBJECT_MEMORY)) => {
                    last_status = status;
                    if attempt + 1 < MAX_PROBE_BUSY_ATTEMPTS {
                        let wait = self.signing.busy_backoff.min(remaining);
                        if !wait.is_zero() {
                            std::thread::sleep(wait);
                        }
                    }
                }
                Err(status) => return Err(pcp_probe_error(status, Doing::Sign)),
            }
        }
        Err(pcp_probe_error(last_status, Doing::Sign))
    }

    fn probe_hybrid_dpapi_half(
        &self,
        p256_public_key: P256PublicKey,
        m_prime: &[u8],
        ecdsa_der: &[u8],
        ctx: &mut ProbeStepContext<'_>,
    ) -> CapabilityProbeResult {
        if let Err(stopped) = check_probe_tick(ctx) {
            return stopped;
        }
        let seed = match generate_ml_dsa_seed() {
            Ok(seed) => seed,
            Err(err) => {
                return CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::Transient,
                    detail: format!("could not generate temporary ML-DSA-65 seed: {err}"),
                    remediation: "Check the operating system random source and try again."
                        .to_owned(),
                };
            }
        };
        let protected = match self.dpapi.protect(
            seed.as_slice(),
            DPAPI_ENTROPY_ML_DSA_65,
            &Wide::new(DPAPI_DESCR_ML_DSA_65),
        ) {
            Ok(blob) => blob,
            Err(err) => return dpapi_probe_error(err, DpapiDoing::ProbeProtect),
        };
        if let Err(stopped) = check_probe_tick(ctx) {
            return stopped;
        }
        let unprotected = match self.dpapi.unprotect(&protected, DPAPI_ENTROPY_ML_DSA_65) {
            Ok(bytes) => bytes,
            Err(err) => return dpapi_probe_error(err, DpapiDoing::ProbeUnprotect),
        };
        if !bool::from(unprotected.as_slice().ct_eq(seed.as_slice())) {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: "Windows DPAPI unprotected different bytes than were protected during \
                         probe"
                    .to_owned(),
                remediation: "Check this Windows user's DPAPI profile and try again.".to_owned(),
            };
        }

        let ml_dsa_65 = SoftwareMlDsa65Signer::from_seed(&seed);
        let identity = CanonicalIdentity::hybrid(ml_dsa_65.public_key_bytes(), p256_public_key);
        let mldsa_sig = match ml_dsa_65.sign_with_context(m_prime, COMPOSITE_LABEL) {
            Ok(sig) => sig,
            Err(err) => {
                return CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::Transient,
                    detail: format!("temporary ML-DSA-65 probe signing failed: {err}"),
                    remediation: "Try again.".to_owned(),
                };
            }
        };
        let mut combined = Vec::with_capacity(mldsa_sig.len() + ecdsa_der.len());
        combined.extend_from_slice(&mldsa_sig);
        combined.extend_from_slice(ecdsa_der);
        if let Err(err) = identity.verify(ctx.challenge(), &combined) {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: format!(
                    "temporary Windows DPAPI hybrid challenge verification failed: {err}"
                ),
                remediation: "Check the TPM and Windows DPAPI profile and try again.".to_owned(),
            };
        }
        CapabilityProbeResult::Available {
            storage_label: WINDOWS_HYBRID_DPAPI_LABEL.to_owned(),
        }
    }

    /// Probes current-user software ML-DSA-87 storage in strict order:
    /// non-exportable Microsoft Software KSP first, DPAPI ONLY on confirmed
    /// lack of Software KSP ML-DSA support.
    fn probe_software_system(&self, ctx: &mut ProbeStepContext<'_>) -> CapabilityProbeResult {
        match probe_ksp_ephemeral(
            self.ncrypt,
            MlDsaParamSet::MlDsa87,
            ctx.challenge(),
            b"",
            ctx,
        ) {
            KspProbeOutcome::Signed {
                public_key,
                signature,
            } => {
                let ml_dsa_87_pk: [u8; ML_DSA_87_PUBLIC_KEY_LEN] = public_key
                    .try_into()
                    .expect("validated 2592-byte ML-DSA-87 key");
                let identity = CanonicalIdentity::software_ml_dsa_87(&ml_dsa_87_pk);
                if let Err(err) = identity.verify(ctx.challenge(), &signature) {
                    return CapabilityProbeResult::Blocked {
                        cause: CustodyBlockCause::UnknownSupport,
                        detail: format!(
                            "temporary Windows Software KSP ML-DSA-87 probe verification failed: \
                             {err}"
                        ),
                        remediation: "Check Windows cryptographic services and try again."
                            .to_owned(),
                    };
                }
                CapabilityProbeResult::Available {
                    storage_label: WINDOWS_SOFTWARE_KSP_LABEL.to_owned(),
                }
            }
            KspProbeOutcome::Stopped(stopped) => stopped,
            KspProbeOutcome::ConfirmedUnsupported => self.probe_software_dpapi(ctx),
        }
    }

    fn probe_software_dpapi(&self, ctx: &mut ProbeStepContext<'_>) -> CapabilityProbeResult {
        if let Err(stopped) = check_probe_tick(ctx) {
            return stopped;
        }
        let seed = match generate_ml_dsa_seed() {
            Ok(seed) => seed,
            Err(err) => {
                return CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::Transient,
                    detail: format!("could not generate temporary ML-DSA-87 seed: {err}"),
                    remediation: "Check the operating system random source and try again."
                        .to_owned(),
                };
            }
        };
        let protected = match self.dpapi.protect(
            seed.as_slice(),
            DPAPI_ENTROPY_ML_DSA_87,
            &Wide::new(DPAPI_DESCR_ML_DSA_87),
        ) {
            Ok(blob) => blob,
            Err(err) => return dpapi_probe_error(err, DpapiDoing::ProbeProtect),
        };
        if let Err(stopped) = check_probe_tick(ctx) {
            return stopped;
        }
        let unprotected = match self.dpapi.unprotect(&protected, DPAPI_ENTROPY_ML_DSA_87) {
            Ok(bytes) => bytes,
            Err(err) => return dpapi_probe_error(err, DpapiDoing::ProbeUnprotect),
        };
        if !bool::from(unprotected.as_slice().ct_eq(seed.as_slice())) {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: "Windows DPAPI unprotected different bytes than were protected during \
                         probe"
                    .to_owned(),
                remediation: "Check this Windows user's DPAPI profile and try again.".to_owned(),
            };
        }
        let signer = PqIdentitySigner::new(SoftwareMlDsa87Signer::from_seed(&seed));
        if let Err(err) = signer.self_check(ctx.challenge()) {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: format!("Windows DPAPI ML-DSA-87 probe verification failed: {err}"),
                remediation: "Try again.".to_owned(),
            };
        }
        CapabilityProbeResult::Available {
            storage_label: WINDOWS_DPAPI_LABEL.to_owned(),
        }
    }

    /// Creates a Windows hybrid identity: TPM P-256 key under a fresh UUID
    /// paired with either a non-exportable Software KSP ML-DSA-65 key (under
    /// its own UUID) or a DPAPI-protected ML-DSA-65 seed (ONLY on confirmed
    /// lack of Software KSP ML-DSA support). Cleans up any partially created
    /// key on failure after closing open handles first.
    fn create_hybrid(&self) -> Result<BackendCreatedKey, BackendError> {
        let p256_tpm_item = ItemId::random();
        let p256_name = key_name(&p256_tpm_item);
        let (p256_opened, p256_spki, p256_public_key) =
            create_pcp_p256_for_pq(self.ncrypt, &p256_name)?;

        let ksp_item = ItemId::random();
        let ksp_name = key_name(&ksp_item);
        match try_create_ksp_mldsa(self.ncrypt, &ksp_name, MlDsaParamSet::MlDsa65) {
            Ok(KspCreateOutcome::Created {
                opened: ksp_opened,
                public_key,
            }) => {
                let ml_dsa_65_pk: [u8; ML_DSA_65_PUBLIC_KEY_LEN] = public_key
                    .try_into()
                    .expect("validated 1952-byte ML-DSA-65 key");
                let storage = StorageReference::WindowsHybrid {
                    p256_tpm_item,
                    ml_dsa_65: WindowsSoftwareRef::SoftwareKsp { item: ksp_item },
                };
                match spawn_windows_hybrid_signer(
                    self.ncrypt,
                    p256_opened,
                    p256_name.clone(),
                    p256_spki,
                    p256_public_key,
                    WindowsHybridMlDsa65::SoftwareKsp {
                        opened: ksp_opened,
                        name: ksp_name.clone(),
                        public_key: Box::new(ml_dsa_65_pk),
                    },
                    self.signing,
                ) {
                    Ok(signer) => Ok(BackendCreatedKey { storage, signer }),
                    Err(err) => {
                        if let Err(left) = delete_pcp_named(self.ncrypt, &p256_name) {
                            tracing::warn!(
                                "could not delete unused TPM P-256 key {p256_name}: {left}"
                            );
                        }
                        if let Err(left) = delete_ksp_named(self.ncrypt, &ksp_name) {
                            tracing::warn!(
                                "could not delete unused Software KSP key {ksp_name}: {left}"
                            );
                        }
                        Err(err)
                    }
                }
            }
            Ok(KspCreateOutcome::ConfirmedUnsupported) => {
                let seed = match generate_ml_dsa_seed() {
                    Ok(seed) => seed,
                    Err(err) => {
                        drop(p256_opened);
                        let _ = delete_pcp_named(self.ncrypt, &p256_name);
                        return Err(BackendError::Blocked {
                            cause: CustodyBlockCause::Transient,
                            detail: format!("could not generate ML-DSA-65 seed: {err}"),
                            remediation: "Check the operating system random source and try again."
                                .to_owned(),
                        });
                    }
                };
                let protected_seed = match protect_and_verify_dpapi_seed(
                    self.dpapi,
                    &seed,
                    DPAPI_ENTROPY_ML_DSA_65,
                    DPAPI_DESCR_ML_DSA_65,
                ) {
                    Ok(blob) => blob,
                    Err(err) => {
                        drop(p256_opened);
                        if let Err(left) = delete_pcp_named(self.ncrypt, &p256_name) {
                            tracing::warn!(
                                "could not delete unused TPM P-256 key {p256_name}: {left}"
                            );
                        }
                        return Err(err);
                    }
                };
                let ml_dsa_65 = SoftwareMlDsa65Signer::from_seed(&seed);
                drop(seed);
                let storage = StorageReference::WindowsHybrid {
                    p256_tpm_item,
                    ml_dsa_65: WindowsSoftwareRef::DpapiSeed { protected_seed },
                };
                match spawn_windows_hybrid_signer(
                    self.ncrypt,
                    p256_opened,
                    p256_name.clone(),
                    p256_spki,
                    p256_public_key,
                    WindowsHybridMlDsa65::DpapiSoftware(Box::new(ml_dsa_65)),
                    self.signing,
                ) {
                    Ok(signer) => Ok(BackendCreatedKey { storage, signer }),
                    Err(err) => {
                        if let Err(left) = delete_pcp_named(self.ncrypt, &p256_name) {
                            tracing::warn!(
                                "could not delete unused TPM P-256 key {p256_name}: {left}"
                            );
                        }
                        Err(err)
                    }
                }
            }
            Err(err) => {
                // Close TPM handle BEFORE deleting so CNG deletes cleanly.
                drop(p256_opened);
                if let Err(left) = delete_pcp_named(self.ncrypt, &p256_name) {
                    tracing::warn!("could not delete unused TPM P-256 key {p256_name}: {left}");
                }
                Err(err)
            }
        }
    }

    /// Opens an existing Windows hybrid identity from its marker storage ref.
    fn open_hybrid(
        &self,
        p256_tpm_item: &ItemId,
        ml_dsa_65: &WindowsSoftwareRef,
    ) -> Result<PqIdentitySigner, BackendError> {
        let p256_name = key_name(p256_tpm_item);
        let (p256_opened, p256_spki, p256_public_key) =
            open_pcp_p256_for_pq(self.ncrypt, &p256_name)?;

        let ml_dsa_65_component = match ml_dsa_65 {
            WindowsSoftwareRef::SoftwareKsp { item } => {
                let ksp_name = key_name(item);
                let (ksp_opened, public_key) =
                    open_ksp_mldsa(self.ncrypt, &ksp_name, MlDsaParamSet::MlDsa65)?;
                let ml_dsa_65_pk: [u8; ML_DSA_65_PUBLIC_KEY_LEN] = public_key
                    .try_into()
                    .expect("validated 1952-byte ML-DSA-65 key");
                WindowsHybridMlDsa65::SoftwareKsp {
                    opened: ksp_opened,
                    name: ksp_name,
                    public_key: Box::new(ml_dsa_65_pk),
                }
            }
            WindowsSoftwareRef::DpapiSeed { protected_seed } => {
                let seed = unprotect_existing_dpapi_seed(
                    self.dpapi,
                    protected_seed,
                    DPAPI_ENTROPY_ML_DSA_65,
                )?;
                let signer = SoftwareMlDsa65Signer::from_seed(&seed);
                drop(seed);
                WindowsHybridMlDsa65::DpapiSoftware(Box::new(signer))
            }
        };

        spawn_windows_hybrid_signer(
            self.ncrypt,
            p256_opened,
            p256_name,
            p256_spki,
            p256_public_key,
            ml_dsa_65_component,
            self.signing,
        )
    }

    /// Creates a standalone current-user software ML-DSA-87 identity in the
    /// same software order as hybrid: non-exportable Software KSP first, DPAPI
    /// ONLY on confirmed lack of Software KSP ML-DSA support.
    fn create_software_system(&self) -> Result<BackendCreatedKey, BackendError> {
        let ksp_item = ItemId::random();
        let ksp_name = key_name(&ksp_item);
        match try_create_ksp_mldsa(self.ncrypt, &ksp_name, MlDsaParamSet::MlDsa87)? {
            KspCreateOutcome::Created { opened, public_key } => {
                let ml_dsa_87_pk: [u8; ML_DSA_87_PUBLIC_KEY_LEN] = public_key
                    .try_into()
                    .expect("validated 2592-byte ML-DSA-87 key");
                match spawn_windows_ksp_ml_dsa_87_signer(
                    self.ncrypt,
                    opened,
                    ksp_name.clone(),
                    ml_dsa_87_pk,
                    self.signing,
                ) {
                    Ok(signer) => Ok(BackendCreatedKey {
                        storage: StorageReference::WindowsSoftwareKsp { item: ksp_item },
                        signer,
                    }),
                    Err(err) => {
                        if let Err(left) = delete_ksp_named(self.ncrypt, &ksp_name) {
                            tracing::warn!(
                                "could not delete unused Software KSP key {ksp_name}: {left}"
                            );
                        }
                        Err(err)
                    }
                }
            }
            KspCreateOutcome::ConfirmedUnsupported => {
                let (software_signer, seed) =
                    SoftwareMlDsa87Signer::generate().map_err(|err| BackendError::Blocked {
                        cause: CustodyBlockCause::Transient,
                        detail: format!("could not generate software ML-DSA-87 key: {err}"),
                        remediation: "Check the operating system random source and try again."
                            .to_owned(),
                    })?;
                let protected_seed = protect_and_verify_dpapi_seed(
                    self.dpapi,
                    &seed,
                    DPAPI_ENTROPY_ML_DSA_87,
                    DPAPI_DESCR_ML_DSA_87,
                )?;
                drop(seed);
                Ok(BackendCreatedKey {
                    storage: StorageReference::WindowsDpapiSeed { protected_seed },
                    signer: PqIdentitySigner::new(ScheduledSigner::new_software(
                        software_signer,
                        SigningSchedulerConfig::default(),
                    )),
                })
            }
        }
    }

    fn open_software_ksp(&self, item: &ItemId) -> Result<PqIdentitySigner, BackendError> {
        let ksp_name = key_name(item);
        let (opened, public_key) = open_ksp_mldsa(self.ncrypt, &ksp_name, MlDsaParamSet::MlDsa87)?;
        let ml_dsa_87_pk: [u8; ML_DSA_87_PUBLIC_KEY_LEN] = public_key
            .try_into()
            .expect("validated 2592-byte ML-DSA-87 key");
        spawn_windows_ksp_ml_dsa_87_signer(
            self.ncrypt,
            opened,
            ksp_name,
            ml_dsa_87_pk,
            self.signing,
        )
    }

    fn open_software_dpapi(&self, protected_seed: &[u8]) -> Result<PqIdentitySigner, BackendError> {
        let seed =
            unprotect_existing_dpapi_seed(self.dpapi, protected_seed, DPAPI_ENTROPY_ML_DSA_87)?;
        let software_signer = SoftwareMlDsa87Signer::from_seed(&seed);
        drop(seed);
        Ok(PqIdentitySigner::new(ScheduledSigner::new_software(
            software_signer,
            SigningSchedulerConfig::default(),
        )))
    }
}

#[cfg_attr(not(test), allow(dead_code))]
impl<N: NCrypt, D: Dpapi> IdentityBackend for WindowsIdentityBackend<N, D> {
    fn platform_names(&self) -> PlatformStorageNames {
        PlatformStorageNames {
            hardware: TPM.to_owned(),
            hybrid: WINDOWS_HYBRID_KSP_LABEL.to_owned(),
            software_system: WINDOWS_SOFTWARE_KSP_LABEL.to_owned(),
            software_file: "an owner-only file in the data directory".to_owned(),
        }
    }

    fn is_supported_storage_platform(&self, storage: &StorageReference) -> bool {
        matches!(
            storage,
            StorageReference::WindowsHybrid { .. }
                | StorageReference::WindowsSoftwareKsp { .. }
                | StorageReference::WindowsDpapiSeed { .. }
                | StorageReference::SoftwareFile { .. }
        )
    }

    fn probe_capability(
        &self,
        target: ProbeTarget,
        ctx: &mut ProbeStepContext<'_>,
    ) -> CapabilityProbeResult {
        match target {
            ProbeTarget::HardwareMlDsa87 | ProbeTarget::HardwareMlDsa65 => {
                CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::DeferredPlatformSupport,
                    detail: "native TPM ML-DSA signing is not used on Windows yet".to_owned(),
                    remedy: None,
                }
            }
            ProbeTarget::Hybrid => self.probe_hybrid(ctx),
            ProbeTarget::SoftwareSystem => self.probe_software_system(ctx),
        }
    }

    fn create(
        &self,
        target: BackendCreateTarget,
        _label: &str,
    ) -> Result<BackendCreatedKey, BackendError> {
        match target {
            BackendCreateTarget::HardwareMlDsa87 | BackendCreateTarget::HardwareMlDsa65 => {
                Err(BackendError::Unsupported {
                    detail: "native TPM ML-DSA signing is not used on Windows yet".to_owned(),
                })
            }
            BackendCreateTarget::Hybrid => self.create_hybrid(),
            BackendCreateTarget::SoftwareSystem => self.create_software_system(),
        }
    }

    fn open(
        &self,
        kind: IdentityKind,
        storage: &StorageReference,
    ) -> Result<PqIdentitySigner, BackendError> {
        match (kind, storage) {
            (
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                StorageReference::WindowsHybrid {
                    p256_tpm_item,
                    ml_dsa_65,
                },
            ) => self.open_hybrid(p256_tpm_item, ml_dsa_65),
            (IdentityKind::SoftwareMlDsa87, StorageReference::WindowsSoftwareKsp { item }) => {
                self.open_software_ksp(item)
            }
            (
                IdentityKind::SoftwareMlDsa87,
                StorageReference::WindowsDpapiSeed { protected_seed },
            ) => self.open_software_dpapi(protected_seed),
            (
                _,
                StorageReference::WindowsHybrid { .. }
                | StorageReference::WindowsSoftwareKsp { .. }
                | StorageReference::WindowsDpapiSeed { .. },
            ) => Err(BackendError::Permanent {
                cause: PermanentLossCause::AlgorithmMismatch,
                detail: format!(
                    "Windows storage reference ({}) does not match declared identity {kind:?}",
                    storage.storage_name()
                ),
            }),
            (_, StorageReference::SoftwareFile { .. }) => Err(BackendError::Permanent {
                cause: PermanentLossCause::CorruptMaterial,
                detail: "owner-only file identities are opened directly by identity custody"
                    .to_owned(),
            }),
            _ => Err(BackendError::Permanent {
                cause: PermanentLossCause::PlatformMismatch,
                detail: format!(
                    "identity marker expects {} from another platform",
                    storage.storage_name()
                ),
            }),
        }
    }

    fn delete_external(&self, storage: &StorageReference) -> Result<(), BackendError> {
        match storage {
            StorageReference::WindowsHybrid {
                p256_tpm_item,
                ml_dsa_65,
            } => {
                let p256_result = delete_pcp_named(self.ncrypt, &key_name(p256_tpm_item));
                let ksp_result = match ml_dsa_65 {
                    WindowsSoftwareRef::SoftwareKsp { item } => {
                        delete_ksp_named(self.ncrypt, &key_name(item))
                    }
                    WindowsSoftwareRef::DpapiSeed { .. } => Ok(()),
                };
                p256_result.and(ksp_result)
            }
            StorageReference::WindowsSoftwareKsp { item } => {
                delete_ksp_named(self.ncrypt, &key_name(item))
            }
            StorageReference::WindowsDpapiSeed { .. } | StorageReference::SoftwareFile { .. } => {
                Ok(())
            }
            _ => Err(BackendError::Permanent {
                cause: PermanentLossCause::PlatformMismatch,
                detail: format!(
                    "identity marker expects {} from another platform",
                    storage.storage_name()
                ),
            }),
        }
    }
}

/// The post-quantum Windows [`IdentityBackend`] backed by CNG (Platform Crypto
/// Provider for TPM P-256 + Microsoft Software Key Storage Provider for
/// ML-DSA where supported) and current-user DPAPI otherwise.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn platform_windows_identity_backend(
    signing: HardwareSigning,
) -> Arc<dyn IdentityBackend> {
    static NCRYPT: WindowsNCrypt = WindowsNCrypt;
    static DPAPI: WindowsDpapi = WindowsDpapi;
    Arc::new(WindowsIdentityBackend::new(&NCRYPT, &DPAPI, signing))
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, VecDeque},
        sync::{Arc, Mutex},
        time::Duration,
    };

    use super::*;

    /// Pure-Rust NIST P-256 scalar multiplication and ECDSA signing over a raw
    /// 32-byte SHA-256 digest for tests. `ring` only signs messages (hashing
    /// internally), whereas Windows CNG `NCryptSignHash` signs a precomputed
    /// 32-byte digest directly; using raw-digest P-256 signing lets fake CNG
    /// produce real signatures that verify under `ring` and `shaman_identity`.
    mod fake_p256 {
        use ring::rand::{SecureRandom as _, SystemRandom};

        const P: [u64; 4] = [
            0xffff_ffff_ffff_ffff,
            0x0000_0000_ffff_ffff,
            0x0000_0000_0000_0000,
            0xffff_ffff_0000_0001,
        ];
        const P_MINUS_2: [u64; 4] = [
            0xffff_ffff_ffff_fffd,
            0x0000_0000_ffff_ffff,
            0x0000_0000_0000_0000,
            0xffff_ffff_0000_0001,
        ];
        const N: [u64; 4] = [
            0xf3b9_cac2_fc63_2551,
            0xbce6_faad_a717_9e84,
            0xffff_ffff_ffff_ffff,
            0xffff_ffff_0000_0000,
        ];
        const N_MINUS_2: [u64; 4] = [
            0xf3b9_cac2_fc63_254f,
            0xbce6_faad_a717_9e84,
            0xffff_ffff_ffff_ffff,
            0xffff_ffff_0000_0000,
        ];
        const GX: [u64; 4] = [
            0xf4a1_3945_d898_c296,
            0x7703_7d81_2deb_33a0,
            0xf8bc_e6e5_63a4_40f2,
            0x6b17_d1f2_e12c_4247,
        ];
        const GY: [u64; 4] = [
            0xcbb6_4068_37bf_51f5,
            0x2bce_3357_6b31_5ece,
            0x8ee7_eb4a_7c0f_9e16,
            0x4fe3_42e2_fe1a_7f9b,
        ];

        const ZERO: [u64; 4] = [0, 0, 0, 0];
        const ONE: [u64; 4] = [1, 0, 0, 0];
        const THREE: [u64; 4] = [3, 0, 0, 0];

        #[derive(Clone, Copy)]
        struct JacPoint {
            x: [u64; 4],
            y: [u64; 4],
            z: [u64; 4],
            infinity: bool,
        }

        const JAC_INFINITY: JacPoint = JacPoint {
            x: ZERO,
            y: ONE,
            z: ZERO,
            infinity: true,
        };

        fn from_be_bytes(bytes: &[u8; 32]) -> [u64; 4] {
            [
                u64::from_be_bytes(bytes[24..32].try_into().unwrap()),
                u64::from_be_bytes(bytes[16..24].try_into().unwrap()),
                u64::from_be_bytes(bytes[8..16].try_into().unwrap()),
                u64::from_be_bytes(bytes[0..8].try_into().unwrap()),
            ]
        }

        fn to_be_bytes(limbs: [u64; 4]) -> [u8; 32] {
            let mut out = [0u8; 32];
            out[0..8].copy_from_slice(&limbs[3].to_be_bytes());
            out[8..16].copy_from_slice(&limbs[2].to_be_bytes());
            out[16..24].copy_from_slice(&limbs[1].to_be_bytes());
            out[24..32].copy_from_slice(&limbs[0].to_be_bytes());
            out
        }

        fn ge(a: &[u64; 4], b: &[u64; 4]) -> bool {
            for i in (0..4).rev() {
                if a[i] != b[i] {
                    return a[i] > b[i];
                }
            }
            true
        }

        fn add_raw(a: &[u64; 4], b: &[u64; 4]) -> ([u64; 4], bool) {
            let mut out = [0u64; 4];
            let mut carry = 0u128;
            for i in 0..4 {
                let sum = u128::from(a[i]) + u128::from(b[i]) + carry;
                out[i] = sum as u64;
                carry = sum >> 64;
            }
            (out, carry != 0)
        }

        fn sub_raw(a: &[u64; 4], b: &[u64; 4]) -> ([u64; 4], bool) {
            let mut out = [0u64; 4];
            let mut borrow = 0u128;
            for i in 0..4 {
                let lhs = u128::from(a[i]);
                let rhs = u128::from(b[i]) + borrow;
                if lhs >= rhs {
                    out[i] = (lhs - rhs) as u64;
                    borrow = 0;
                } else {
                    out[i] = ((1u128 << 64) + lhs - rhs) as u64;
                    borrow = 1;
                }
            }
            (out, borrow != 0)
        }

        fn add_mod(a: &[u64; 4], b: &[u64; 4], m: &[u64; 4]) -> [u64; 4] {
            let (sum, carry) = add_raw(a, b);
            if carry || ge(&sum, m) {
                sub_raw(&sum, m).0
            } else {
                sum
            }
        }

        fn sub_mod(a: &[u64; 4], b: &[u64; 4], m: &[u64; 4]) -> [u64; 4] {
            let (diff, borrow) = sub_raw(a, b);
            if borrow { add_raw(&diff, m).0 } else { diff }
        }

        fn mul_mod(a: &[u64; 4], b: &[u64; 4], m: &[u64; 4]) -> [u64; 4] {
            let mut acc = ZERO;
            for limb in b.iter().rev() {
                for bit in (0..64).rev() {
                    acc = add_mod(&acc, &acc, m);
                    if (limb >> bit) & 1 == 1 {
                        acc = add_mod(&acc, a, m);
                    }
                }
            }
            acc
        }

        fn pow_mod(base: &[u64; 4], exp: &[u64; 4], m: &[u64; 4]) -> [u64; 4] {
            let mut result = ONE;
            let mut cur = *base;
            for limb in exp {
                for bit in 0..64 {
                    if (limb >> bit) & 1 == 1 {
                        result = mul_mod(&result, &cur, m);
                    }
                    cur = mul_mod(&cur, &cur, m);
                }
            }
            result
        }

        fn jac_double(pt: JacPoint) -> JacPoint {
            if pt.infinity || pt.y == ZERO {
                return JAC_INFINITY;
            }
            let delta = mul_mod(&pt.z, &pt.z, &P);
            let gamma = mul_mod(&pt.y, &pt.y, &P);
            let beta = mul_mod(&pt.x, &gamma, &P);
            let alpha = mul_mod(
                &THREE,
                &mul_mod(&sub_mod(&pt.x, &delta, &P), &add_mod(&pt.x, &delta, &P), &P),
                &P,
            );
            let beta2 = add_mod(&beta, &beta, &P);
            let beta4 = add_mod(&beta2, &beta2, &P);
            let beta8 = add_mod(&beta4, &beta4, &P);
            let x3 = sub_mod(&mul_mod(&alpha, &alpha, &P), &beta8, &P);
            let y_plus_z = add_mod(&pt.y, &pt.z, &P);
            let z3 = sub_mod(
                &sub_mod(&mul_mod(&y_plus_z, &y_plus_z, &P), &gamma, &P),
                &delta,
                &P,
            );
            let gamma2 = mul_mod(&gamma, &gamma, &P);
            let gamma2_2 = add_mod(&gamma2, &gamma2, &P);
            let gamma2_4 = add_mod(&gamma2_2, &gamma2_2, &P);
            let gamma2_8 = add_mod(&gamma2_4, &gamma2_4, &P);
            let y3 = sub_mod(
                &mul_mod(&alpha, &sub_mod(&beta4, &x3, &P), &P),
                &gamma2_8,
                &P,
            );
            JacPoint {
                x: x3,
                y: y3,
                z: z3,
                infinity: false,
            }
        }

        fn jac_add_affine(pt: JacPoint, x2: &[u64; 4], y2: &[u64; 4]) -> JacPoint {
            if pt.infinity {
                return JacPoint {
                    x: *x2,
                    y: *y2,
                    z: ONE,
                    infinity: false,
                };
            }
            let z1z1 = mul_mod(&pt.z, &pt.z, &P);
            let u2 = mul_mod(x2, &z1z1, &P);
            let s2 = mul_mod(y2, &mul_mod(&pt.z, &z1z1, &P), &P);
            let h = sub_mod(&u2, &pt.x, &P);
            let r = sub_mod(&s2, &pt.y, &P);
            if h == ZERO {
                if r == ZERO {
                    return jac_double(pt);
                }
                return JAC_INFINITY;
            }
            let hh = mul_mod(&h, &h, &P);
            let hhh = mul_mod(&h, &hh, &P);
            let v = mul_mod(&pt.x, &hh, &P);
            let v2 = add_mod(&v, &v, &P);
            let x3 = sub_mod(&sub_mod(&mul_mod(&r, &r, &P), &hhh, &P), &v2, &P);
            let y3 = sub_mod(
                &mul_mod(&r, &sub_mod(&v, &x3, &P), &P),
                &mul_mod(&pt.y, &hhh, &P),
                &P,
            );
            let z3 = mul_mod(&pt.z, &h, &P);
            JacPoint {
                x: x3,
                y: y3,
                z: z3,
                infinity: false,
            }
        }

        fn scalar_mul_generator(k: &[u64; 4]) -> Option<([u64; 4], [u64; 4])> {
            let mut acc = JAC_INFINITY;
            for limb in k.iter().rev() {
                for bit in (0..64).rev() {
                    acc = jac_double(acc);
                    if (limb >> bit) & 1 == 1 {
                        acc = jac_add_affine(acc, &GX, &GY);
                    }
                }
            }
            if acc.infinity {
                return None;
            }
            let z_inv = pow_mod(&acc.z, &P_MINUS_2, &P);
            let z_inv2 = mul_mod(&z_inv, &z_inv, &P);
            let z_inv3 = mul_mod(&z_inv2, &z_inv, &P);
            Some((mul_mod(&acc.x, &z_inv2, &P), mul_mod(&acc.y, &z_inv3, &P)))
        }

        fn random_scalar() -> [u64; 4] {
            let rng = SystemRandom::new();
            loop {
                let mut bytes = [0u8; 32];
                rng.fill(&mut bytes).unwrap();
                let s = from_be_bytes(&bytes);
                if s != ZERO && !ge(&s, &N) {
                    return s;
                }
            }
        }

        pub(super) fn generate_scalar() -> [u8; 32] {
            to_be_bytes(random_scalar())
        }

        pub(super) fn public_xy(scalar_bytes: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
            let d = from_be_bytes(scalar_bytes);
            let (qx, qy) = scalar_mul_generator(&d).expect("non-zero scalar");
            (to_be_bytes(qx), to_be_bytes(qy))
        }

        pub(super) fn sign_digest(
            scalar_bytes: &[u8; 32],
            digest: &[u8; 32],
        ) -> ([u8; 32], [u8; 32]) {
            let d = from_be_bytes(scalar_bytes);
            let mut z = from_be_bytes(digest);
            if ge(&z, &N) {
                z = sub_raw(&z, &N).0;
            }
            loop {
                let k = random_scalar();
                let Some((rx, _)) = scalar_mul_generator(&k) else {
                    continue;
                };
                let mut r = rx;
                if ge(&r, &N) {
                    r = sub_raw(&r, &N).0;
                }
                if r == ZERO {
                    continue;
                }
                let k_inv = pow_mod(&k, &N_MINUS_2, &N);
                let rd = mul_mod(&r, &d, &N);
                let s = mul_mod(&k_inv, &add_mod(&z, &rd, &N), &N);
                if s == ZERO {
                    continue;
                }
                return (to_be_bytes(r), to_be_bytes(s));
            }
        }
    }

    /// Which CNG storage provider a fake handle belongs to.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum ProviderKind {
        Platform,
        SoftwareKsp,
    }

    /// The CNG calls a [`FakeNCrypt`] can be made to fail.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Call {
        OpenStorageProvider,
        IsAlgSupported,
        CreatePersistedKey,
        SetProperty,
        FinalizeKey,
        OpenKey,
        ExportKey,
        SignHash,
        SignPqdsa,
        DeleteKey,
    }

    /// Private key material held inside [`FakeNCrypt`].
    #[derive(Clone)]
    enum FakeKeyMaterial {
        P256([u8; 32]),
        PendingMlDsa { param_set: Option<MlDsaParamSet> },
        MlDsa65([u8; ML_DSA_SEED_LEN]),
        MlDsa87([u8; ML_DSA_SEED_LEN]),
    }

    /// An object a [`FakeNCrypt`] handle is open on.
    enum Object {
        Provider(ProviderKind),
        Key {
            provider: ProviderKind,
            name: Option<Wide>,
            material: FakeKeyMaterial,
            export_policy: u32,
            finalized: bool,
        },
    }

    struct FakeState {
        next_handle: RawHandle,
        /// Each handle open, and what on.
        open: HashMap<RawHandle, Object>,
        /// Handles no longer reaching their object, as after the machine
        /// slept: open still, until freed.
        stale: Vec<RawHandle>,
        /// Each persisted key kept, by `(provider, name)`.
        kept: HashMap<(ProviderKind, Wide), FakeKeyMaterial>,
        /// Global queued failures per call.
        failing: HashMap<Call, VecDeque<SecurityStatus>>,
        /// Provider-scoped queued failures per `(provider, call)`.
        failing_on: HashMap<(ProviderKind, Call), VecDeque<SecurityStatus>>,
        /// Each call taking flags, and the flags it was given.
        flags: Vec<(Call, u32)>,
        /// Every call, in turn.
        calls: Vec<Call>,
        /// Every `NCryptSetProperty` recorded: `(provider, property, value, flags)`.
        properties_set: Vec<(ProviderKind, String, Vec<u8>, u32)>,
        /// Every `sign_pqdsa` context + flags recorded.
        pqdsa_signs: Vec<(Vec<u8>, u32)>,
        /// How many frees came of a handle not open: freed already, or
        /// freed by a delete.
        bad_frees: usize,
        /// Whether `NCryptCreatePersistedKey` refuses the silent flag, as
        /// Windows documents no such flag for it.
        refusing_silent_create: bool,
        /// Whether `Microsoft Software Key Storage Provider` supports `ML-DSA`.
        ksp_supports_mldsa: bool,
        /// Whether Software KSP supports ML-DSA-65 specifically.
        ksp_supports_65: bool,
        /// Whether Software KSP supports ML-DSA-87 specifically.
        ksp_supports_87: bool,
        /// Optional one-shot replacement blob for `ExportKey`.
        override_export_blob: VecDeque<Vec<u8>>,
    }

    impl Default for FakeState {
        fn default() -> Self {
            Self {
                next_handle: 0,
                open: HashMap::new(),
                stale: Vec::new(),
                kept: HashMap::new(),
                failing: HashMap::new(),
                failing_on: HashMap::new(),
                flags: Vec::new(),
                calls: Vec::new(),
                properties_set: Vec::new(),
                pqdsa_signs: Vec::new(),
                bad_frees: 0,
                refusing_silent_create: false,
                ksp_supports_mldsa: true,
                ksp_supports_65: true,
                ksp_supports_87: true,
                override_export_blob: VecDeque::new(),
            }
        }
    }

    /// CNG's Platform Crypto Provider and Microsoft Software Key Storage
    /// Provider held in memory for tests: every P-256 key signs raw SHA-256
    /// digests via `fake_p256`, every ML-DSA key signs via `shaman_identity`,
    /// and every handle and flag is tracked so leaks, double frees, and flag
    /// violations are caught on every platform.
    #[derive(Default)]
    struct FakeNCrypt(Mutex<FakeState>);

    impl FakeNCrypt {
        /// A fake CNG for the rest of the test run, as a store borrows it.
        fn leaked() -> &'static Self {
            Box::leak(Box::default())
        }

        fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
            self.0.lock().unwrap()
        }

        /// Fails the next call of the kind `call` with `status`, after any
        /// failures already queued for it.
        fn fail_next(&self, call: Call, status: SecurityStatus) {
            self.state()
                .failing
                .entry(call)
                .or_default()
                .push_back(status);
        }

        /// Fails the next call of the kind `call` on `provider` with `status`.
        fn fail_next_on(&self, provider: ProviderKind, call: Call, status: SecurityStatus) {
            self.state()
                .failing_on
                .entry((provider, call))
                .or_default()
                .push_back(status);
        }

        /// Configures whether Software KSP reports `ML-DSA` support.
        fn set_ksp_ml_dsa_support(&self, supported: bool) {
            self.state().ksp_supports_mldsa = supported;
        }

        /// Configures whether Software KSP accepts parameter set `65` / `87`.
        fn set_ksp_param_set_support(&self, support_65: bool, support_87: bool) {
            let mut state = self.state();
            state.ksp_supports_65 = support_65;
            state.ksp_supports_87 = support_87;
        }

        /// How many handles are open.
        fn open_handles(&self) -> usize {
            self.state().open.len()
        }

        /// How many frees came of a handle not open.
        fn bad_frees(&self) -> usize {
            self.state().bad_frees
        }

        /// The names of the keys kept in Platform Crypto Provider.
        fn kept(&self) -> Vec<String> {
            self.kept_in(ProviderKind::Platform)
        }

        /// The names of the keys kept in `provider`.
        fn kept_in(&self, provider: ProviderKind) -> Vec<String> {
            self.state()
                .kept
                .keys()
                .filter(|(p, _)| *p == provider)
                .map(|(_, name)| name.text())
                .collect()
        }

        /// Total number of persisted keys across both providers.
        fn total_kept(&self) -> usize {
            self.state().kept.len()
        }

        /// How many calls of the kind `call` it has been asked.
        fn calls(&self, call: Call) -> usize {
            self.state()
                .calls
                .iter()
                .filter(|made| **made == call)
                .count()
        }

        /// Total CNG calls recorded.
        fn total_calls(&self) -> usize {
            self.state().calls.len()
        }

        /// Each call taking flags, and the flags it was given.
        fn flags(&self) -> Vec<(Call, u32)> {
            self.state().flags.clone()
        }

        /// All `NCryptSetProperty` calls recorded.
        fn properties_set(&self) -> Vec<(ProviderKind, String, Vec<u8>, u32)> {
            self.state().properties_set.clone()
        }

        /// All `sign_pqdsa` contexts and flags recorded.
        fn pqdsa_signs(&self) -> Vec<(Vec<u8>, u32)> {
            self.state().pqdsa_signs.clone()
        }

        /// Leaves every handle open no longer reaching its object, as the
        /// machine sleeping does.
        fn invalidate_handles(&self) {
            let mut state = self.state();
            state.stale = state.open.keys().copied().collect();
        }

        /// Leaves open handles belonging to `provider` stale.
        fn invalidate_provider_handles(&self, provider: ProviderKind) {
            let mut state = self.state();
            let matching: Vec<RawHandle> = state
                .open
                .iter()
                .filter_map(|(&handle, obj)| match obj {
                    Object::Provider(p) | Object::Key { provider: p, .. } if *p == provider => {
                        Some(handle)
                    }
                    _ => None,
                })
                .collect();
            state.stale.extend(matching);
        }

        /// Forgets every key it keeps in Platform Crypto Provider, as a
        /// cleared TPM does.
        fn clear(&self) {
            self.clear_provider(ProviderKind::Platform);
        }

        /// Forgets every key kept in `provider`.
        fn clear_provider(&self, provider: ProviderKind) {
            self.state().kept.retain(|(p, _), _| *p != provider);
        }

        /// Has `NCryptCreatePersistedKey` refuse the silent flag
        /// (`NTE_BAD_FLAGS`).
        fn refuse_silent_create(&self) {
            self.state().refusing_silent_create = true;
        }

        /// Keeps another P-256 key by each name kept in Platform Crypto Provider.
        fn replace_keys(&self) {
            for ((provider, _), material) in &mut self.state().kept {
                if *provider == ProviderKind::Platform {
                    *material = FakeKeyMaterial::P256(fake_p256::generate_scalar());
                }
            }
        }

        /// Inserts or replaces a named key in `provider` with `material`.
        fn insert_key(&self, provider: ProviderKind, name: &str, material: FakeKeyMaterial) {
            self.state()
                .kept
                .insert((provider, Wide::new(name)), material);
        }

        /// Records `call` (and optional `flags`) and pops a queued failure if any.
        fn called(
            &self,
            provider: Option<ProviderKind>,
            call: Call,
            flags: Option<u32>,
        ) -> Result<(), SecurityStatus> {
            let mut state = self.state();
            state.calls.push(call);
            if let Some(flags) = flags {
                state.flags.push((call, flags));
            }
            if let Some(provider) = provider
                && let Some(status) = state
                    .failing_on
                    .get_mut(&(provider, call))
                    .and_then(VecDeque::pop_front)
            {
                return Err(status);
            }
            match state.failing.get_mut(&call).and_then(VecDeque::pop_front) {
                Some(status) => Err(status),
                None => Ok(()),
            }
        }

        /// A new handle open on `object`.
        fn opened(state: &mut FakeState, object: Object) -> RawHandle {
            state.next_handle += 1;
            let handle = state.next_handle;
            state.open.insert(handle, object);
            handle
        }

        fn key_provider(state: &FakeState, handle: RawHandle) -> Option<ProviderKind> {
            match state.open.get(&handle) {
                Some(Object::Key { provider, .. }) | Some(Object::Provider(provider)) => {
                    Some(*provider)
                }
                None => None,
            }
        }

        /// The key `handle` is open on.
        fn key_of(
            state: &FakeState,
            handle: RawHandle,
        ) -> Result<(ProviderKind, Option<Wide>, FakeKeyMaterial, bool), SecurityStatus> {
            if state.stale.contains(&handle) {
                return Err(NTE_INVALID_HANDLE);
            }
            match state.open.get(&handle) {
                Some(Object::Key {
                    provider,
                    name,
                    material,
                    finalized,
                    ..
                }) => Ok((*provider, name.clone(), material.clone(), *finalized)),
                _ => Err(NTE_INVALID_HANDLE),
            }
        }

        /// Whether `handle` is open on a provider that still reaches it.
        fn provider_of(
            state: &FakeState,
            handle: RawHandle,
        ) -> Result<ProviderKind, SecurityStatus> {
            match state.open.get(&handle) {
                Some(Object::Provider(kind)) if !state.stale.contains(&handle) => Ok(*kind),
                _ => Err(NTE_INVALID_HANDLE),
            }
        }
    }

    fn build_pqdsa_public_blob(param_name: &str, public_key: &[u8]) -> Vec<u8> {
        let param_bytes = Wide::new(param_name).as_le_bytes();
        let mut blob =
            Vec::with_capacity(PQDSA_KEY_BLOB_HEADER + param_bytes.len() + public_key.len());
        blob.extend_from_slice(&ML_DSA_PUBLIC_MAGIC.to_le_bytes());
        blob.extend_from_slice(&(param_bytes.len() as u32).to_le_bytes());
        blob.extend_from_slice(&(public_key.len() as u32).to_le_bytes());
        blob.extend_from_slice(&param_bytes);
        blob.extend_from_slice(public_key);
        blob
    }

    impl NCrypt for FakeNCrypt {
        fn open_storage_provider(&self, provider: &Wide) -> Result<RawHandle, SecurityStatus> {
            let kind = match provider.text().as_str() {
                PLATFORM_PROVIDER => ProviderKind::Platform,
                SOFTWARE_KSP_PROVIDER => ProviderKind::SoftwareKsp,
                other => panic!("unexpected CNG provider {other:?}"),
            };
            self.called(Some(kind), Call::OpenStorageProvider, None)?;
            Ok(Self::opened(&mut self.state(), Object::Provider(kind)))
        }

        fn is_alg_supported(
            &self,
            provider: RawHandle,
            algorithm: &Wide,
            flags: u32,
        ) -> Result<(), SecurityStatus> {
            let kind = Self::key_provider(&self.state(), provider);
            self.called(kind, Call::IsAlgSupported, Some(flags))?;
            let state = self.state();
            let kind = Self::provider_of(&state, provider)?;
            match (kind, algorithm.text().as_str()) {
                (ProviderKind::Platform, ECDSA_P256) => Ok(()),
                (ProviderKind::SoftwareKsp, ML_DSA_ALGORITHM) if state.ksp_supports_mldsa => Ok(()),
                _ => Err(NTE_NOT_SUPPORTED),
            }
        }

        fn create_persisted_key(
            &self,
            provider: RawHandle,
            algorithm: &Wide,
            name: Option<&Wide>,
            flags: u32,
        ) -> Result<RawHandle, SecurityStatus> {
            let kind = Self::key_provider(&self.state(), provider);
            self.called(kind, Call::CreatePersistedKey, Some(flags))?;
            let mut state = self.state();
            if state.refusing_silent_create && flags & NCRYPT_SILENT_FLAG != 0 {
                return Err(NTE_BAD_FLAGS);
            }
            let kind = Self::provider_of(&state, provider)?;
            let material = match (kind, algorithm.text().as_str()) {
                (ProviderKind::Platform, ECDSA_P256) => {
                    FakeKeyMaterial::P256(fake_p256::generate_scalar())
                }
                (ProviderKind::SoftwareKsp, ML_DSA_ALGORITHM) => {
                    if !state.ksp_supports_mldsa {
                        return Err(NTE_NOT_SUPPORTED);
                    }
                    FakeKeyMaterial::PendingMlDsa { param_set: None }
                }
                (_, other) => panic!("unexpected algorithm {other:?} on {kind:?}"),
            };
            Ok(Self::opened(
                &mut state,
                Object::Key {
                    provider: kind,
                    name: name.cloned(),
                    material,
                    export_policy: 0,
                    finalized: false,
                },
            ))
        }

        fn set_property(
            &self,
            object: RawHandle,
            property: &Wide,
            value: &[u8],
            flags: u32,
        ) -> Result<(), SecurityStatus> {
            let kind = Self::key_provider(&self.state(), object);
            self.called(kind, Call::SetProperty, Some(flags))?;
            let mut state = self.state();
            if state.stale.contains(&object) {
                return Err(NTE_INVALID_HANDLE);
            }
            let prop_name = property.text();
            let (ksp_65, ksp_87) = (state.ksp_supports_65, state.ksp_supports_87);
            let Some(Object::Key {
                provider,
                material,
                export_policy,
                finalized,
                ..
            }) = state.open.get_mut(&object)
            else {
                return Err(NTE_INVALID_HANDLE);
            };
            let provider_kind = *provider;
            assert!(!*finalized, "properties must be set before finalize_key");
            match prop_name.as_str() {
                PARAMETER_SET_NAME_PROPERTY => {
                    let units: Vec<u16> = value
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&chunk| u16::from_le_bytes(chunk))
                        .collect();
                    let trimmed = units.strip_suffix(&[0]).unwrap_or(&units);
                    let text = String::from_utf16(trimmed).expect("valid UTF-16 param set");
                    let param_set = match text.as_str() {
                        "65" if ksp_65 => MlDsaParamSet::MlDsa65,
                        "87" if ksp_87 => MlDsaParamSet::MlDsa87,
                        _ => return Err(NTE_NOT_SUPPORTED),
                    };
                    if let FakeKeyMaterial::PendingMlDsa { param_set: slot } = material {
                        *slot = Some(param_set);
                    } else {
                        return Err(NTE_NOT_SUPPORTED);
                    }
                }
                EXPORT_POLICY_PROPERTY => {
                    let policy = u32::from_le_bytes(value.try_into().expect("4-byte DWORD"));
                    assert_eq!(
                        policy & NCRYPT_ALLOW_EXPORT_FLAG,
                        0,
                        "Software KSP keys must remain non-exportable"
                    );
                    *export_policy = policy;
                }
                other => panic!("unexpected property {other:?}"),
            }
            state
                .properties_set
                .push((provider_kind, prop_name, value.to_vec(), flags));
            Ok(())
        }

        fn finalize_key(&self, key: RawHandle, flags: u32) -> Result<(), SecurityStatus> {
            let kind = Self::key_provider(&self.state(), key);
            self.called(kind, Call::FinalizeKey, Some(flags))?;
            let mut state = self.state();
            let (provider, name, material, _) = Self::key_of(&state, key)?;
            let finalized_material = match material {
                FakeKeyMaterial::P256(scalar) => FakeKeyMaterial::P256(scalar),
                FakeKeyMaterial::PendingMlDsa {
                    param_set: Some(MlDsaParamSet::MlDsa65),
                } => FakeKeyMaterial::MlDsa65(*generate_ml_dsa_seed().unwrap()),
                FakeKeyMaterial::PendingMlDsa {
                    param_set: Some(MlDsaParamSet::MlDsa87),
                } => FakeKeyMaterial::MlDsa87(*generate_ml_dsa_seed().unwrap()),
                FakeKeyMaterial::PendingMlDsa { param_set: None } => {
                    return Err(NTE_INVALID_PARAMETER);
                }
                other => other,
            };
            if let Some(name) = name {
                if state.kept.contains_key(&(provider, name.clone()))
                    && flags & NCRYPT_OVERWRITE_KEY_FLAG == 0
                {
                    return Err(SecurityStatus::of(0x8009_000F)); // NTE_EXISTS
                }
                state
                    .kept
                    .insert((provider, name), finalized_material.clone());
            }
            if let Some(Object::Key {
                material,
                finalized,
                ..
            }) = state.open.get_mut(&key)
            {
                *material = finalized_material;
                *finalized = true;
            }
            Ok(())
        }

        fn open_key(
            &self,
            provider: RawHandle,
            name: &Wide,
            flags: u32,
        ) -> Result<RawHandle, SecurityStatus> {
            let kind = Self::key_provider(&self.state(), provider);
            self.called(kind, Call::OpenKey, Some(flags))?;
            let mut state = self.state();
            let kind = Self::provider_of(&state, provider)?;
            let material = state
                .kept
                .get(&(kind, name.clone()))
                .cloned()
                .ok_or(NTE_BAD_KEYSET)?;
            Ok(Self::opened(
                &mut state,
                Object::Key {
                    provider: kind,
                    name: Some(name.clone()),
                    material,
                    export_policy: 0,
                    finalized: true,
                },
            ))
        }

        fn export_key(
            &self,
            key: RawHandle,
            blob_type: &Wide,
            output: Option<&mut [u8]>,
            flags: u32,
        ) -> Result<usize, SecurityStatus> {
            let kind = Self::key_provider(&self.state(), key);
            self.called(kind, Call::ExportKey, Some(flags))?;
            let mut state = self.state();
            let (_, _, material, finalized) = Self::key_of(&state, key)?;
            assert!(finalized, "only a finalized key is exported");
            let blob = if let Some(overridden) = state.override_export_blob.front() {
                let bytes = overridden.clone();
                if output.is_some() {
                    state.override_export_blob.pop_front();
                }
                bytes
            } else {
                match (blob_type.text().as_str(), material) {
                    (ECC_PUBLIC_BLOB, FakeKeyMaterial::P256(scalar)) => {
                        let (x, y) = fake_p256::public_xy(&scalar);
                        let mut blob = P256_PUBLIC_MAGIC.to_le_bytes().to_vec();
                        blob.extend(32_u32.to_le_bytes());
                        blob.extend_from_slice(&x);
                        blob.extend_from_slice(&y);
                        blob
                    }
                    (PQDSA_PUBLIC_BLOB, FakeKeyMaterial::MlDsa65(seed)) => {
                        let signer = SoftwareMlDsa65Signer::from_seed(&seed);
                        build_pqdsa_public_blob("65", signer.public_key_bytes())
                    }
                    (PQDSA_PUBLIC_BLOB, FakeKeyMaterial::MlDsa87(seed)) => {
                        let signer = SoftwareMlDsa87Signer::from_seed(&seed);
                        build_pqdsa_public_blob("87", signer.public_key_bytes())
                    }
                    (PQDSA_PUBLIC_BLOB, FakeKeyMaterial::P256(_)) => return Err(NTE_BAD_TYPE),
                    (other, _) => panic!("unexpected export blob_type {other:?}"),
                }
            };
            let Some(output) = output else {
                return Ok(blob.len());
            };
            let written = output
                .get_mut(..blob.len())
                .ok_or(SecurityStatus::of(0x8009_0028))?; // NTE_BUFFER_TOO_SMALL
            written.copy_from_slice(&blob);
            Ok(blob.len())
        }

        fn sign_hash(
            &self,
            key: RawHandle,
            digest: &[u8],
            signature: &mut [u8],
            flags: u32,
        ) -> Result<usize, SecurityStatus> {
            let kind = Self::key_provider(&self.state(), key);
            self.called(kind, Call::SignHash, Some(flags))?;
            let (_, _, material, finalized) = Self::key_of(&self.state(), key)?;
            assert!(finalized, "only a finalized key signs");
            let FakeKeyMaterial::P256(scalar) = material else {
                return Err(NTE_BAD_KEY);
            };
            let digest: &[u8; 32] = digest
                .try_into()
                .expect("a 32-byte SHA-256 digest is signed");
            let (r, s) = fake_p256::sign_digest(&scalar, digest);
            let written = signature
                .get_mut(..64)
                .ok_or(SecurityStatus::of(0x8009_0028))?;
            written[..32].copy_from_slice(&r);
            written[32..].copy_from_slice(&s);
            Ok(64)
        }

        fn sign_pqdsa(
            &self,
            key: RawHandle,
            message: &[u8],
            context: &[u8],
            signature: &mut [u8],
            flags: u32,
        ) -> Result<usize, SecurityStatus> {
            let kind = Self::key_provider(&self.state(), key);
            let effective_flags = if context.is_empty() {
                flags
            } else {
                flags | NCRYPT_PAD_PQDSA_FLAG
            };
            self.called(kind, Call::SignPqdsa, Some(effective_flags))?;
            {
                self.state()
                    .pqdsa_signs
                    .push((context.to_vec(), effective_flags));
            }
            let (_, _, material, finalized) = Self::key_of(&self.state(), key)?;
            assert!(finalized, "only a finalized key signs");
            let signed = match material {
                FakeKeyMaterial::MlDsa65(seed) => SoftwareMlDsa65Signer::from_seed(&seed)
                    .sign_with_context(message, context)
                    .expect("ML-DSA-65 signing succeeds")
                    .to_vec(),
                FakeKeyMaterial::MlDsa87(seed) => SoftwareMlDsa87Signer::from_seed(&seed)
                    .sign_with_context(message, context)
                    .expect("ML-DSA-87 signing succeeds")
                    .to_vec(),
                _ => return Err(NTE_BAD_KEY),
            };
            let written = signature
                .get_mut(..signed.len())
                .ok_or(SecurityStatus::of(0x8009_0028))?;
            written.copy_from_slice(&signed);
            Ok(signed.len())
        }

        fn delete_key(&self, key: RawHandle, flags: u32) -> Result<(), SecurityStatus> {
            let kind = Self::key_provider(&self.state(), key);
            self.called(kind, Call::DeleteKey, Some(flags))?;
            let mut state = self.state();
            let (provider, name, _, _) = Self::key_of(&state, key)?;
            if let Some(name) = name {
                state.kept.remove(&(provider, name));
            }
            state.open.remove(&key);
            Ok(())
        }

        fn free_object(&self, handle: RawHandle) -> Result<(), SecurityStatus> {
            let mut state = self.state();
            state.stale.retain(|stale| *stale != handle);
            if state.open.remove(&handle).is_none() {
                state.bad_frees += 1;
                return Err(NTE_INVALID_HANDLE);
            }
            Ok(())
        }
    }

    /// A key a fake CNG keeps as `name`, and a handle open on it.
    fn key_kept_as(
        ncrypt: &'static FakeNCrypt,
        name: &str,
    ) -> (ProviderHandle<FakeNCrypt>, KeyHandle<FakeNCrypt>) {
        let provider = ProviderHandle::open(ncrypt).unwrap();
        let name = Wide::new(name);
        let raw = ncrypt
            .create_persisted_key(provider.0.raw, &Wide::new(ECDSA_P256), Some(&name), 0)
            .unwrap();
        let key = provider.key(raw);
        ncrypt.finalize_key(key.0.raw, 0).unwrap();
        (provider, key)
    }

    /// Deleting a key frees its handle with it, as `NCryptDeleteKey` does
    /// where it succeeds, so the handle is never freed again; where the
    /// delete fails, the handle is open still, and is freed once.
    #[test]
    fn deleting_a_key_frees_its_handle_only_where_the_delete_does() {
        let ncrypt = FakeNCrypt::leaked();
        let (provider, key) = key_kept_as(ncrypt, "deleted");
        key.delete().unwrap();
        assert!(ncrypt.kept().is_empty());
        assert_eq!(ncrypt.open_handles(), 1, "the provider's alone");
        drop(provider);
        assert_eq!(ncrypt.open_handles(), 0);
        assert_eq!(
            ncrypt.bad_frees(),
            0,
            "the deleted key's handle is not freed again"
        );

        let (provider, key) = key_kept_as(ncrypt, "kept");
        ncrypt.fail_next(Call::DeleteKey, TPM_20_E_LOCKOUT);
        assert_eq!(key.delete(), Err(TPM_20_E_LOCKOUT));
        assert_eq!(ncrypt.kept(), ["kept"]);
        drop(provider);
        assert_eq!(ncrypt.open_handles(), 0, "the key's handle is freed");
        assert_eq!(ncrypt.bad_frees(), 0, "once");
    }

    /// CNG's answers are told apart by kind: a PC with no TPM 2.0 has none
    /// to keep a key in, a key the TPM no longer keeps is lost for good, a
    /// logon or session that cannot reach the TPM and a locked-out TPM are
    /// for its user to put right, and anything else may pass.
    #[test]
    fn every_security_status_is_told_apart_by_kind() {
        for (code, unavailable) in [
            (0x8009_0030_u32, "NTE_DEVICE_NOT_READY"),
            (0x8009_0029, "NTE_NOT_SUPPORTED"),
            (0x8028_400F, "TBS_E_TPM_NOT_FOUND"),
        ] {
            let error = hardware_error(status(code), Doing::OpenProvider);
            let HardwareError::Unavailable(HardwareCause::NoHardware(detail)) = &error else {
                panic!("{unavailable} is no TPM: {error:?}");
            };
            assert!(detail.contains(unavailable), "{detail}");
        }
        for code in [0x8009_0016_u32, 0x8009_000D, 0x8028_009F] {
            assert!(
                matches!(
                    hardware_error(status(code), Doing::OpenKey),
                    HardwareError::PermanentRefusal(PermanentLossReason::WindowsKeyLost)
                ),
                "{code:#x}"
            );
        }
        for (code, cause) in [
            (0x8007_0520_u32, HardwareCause::WindowsNetworkLogon),
            (0x8009_0022, HardwareCause::WindowsSilentContext),
            (0x8028_0921, HardwareCause::TpmLockout),
        ] {
            let error = hardware_error(status(code), Doing::OpenKey);
            assert!(
                matches!(&error, HardwareError::FixableBlock(blocked) if *blocked == cause),
                "{code:#x}: {error:?}"
            );
        }
        let error = hardware_error(status(0x8009_0026), Doing::Sign);
        let HardwareError::Transient(transient) = &error else {
            panic!("anything else may pass: {error:?}");
        };
        assert_eq!(
            transient.to_string(),
            "the TPM 2.0 could not sign: CNG answered NTE_INVALID_HANDLE (0x80090026)"
        );
        assert_eq!(
            hardware_error(status(0x8009_ABCD), Doing::Sign).to_string(),
            "the TPM 2.0 could not sign: CNG answered 0x8009ABCD"
        );
    }

    /// A key CNG keeps no longer is lost only where a key was asked for,
    /// and an algorithm CNG cannot do is missing hardware only where it was
    /// asked what it can do: either may pass where anything else was.
    #[test]
    fn what_some_answers_mean_hangs_on_what_was_asked() {
        let lost = |doing| {
            matches!(
                hardware_error(NTE_BAD_KEYSET, doing),
                HardwareError::PermanentRefusal(PermanentLossReason::WindowsKeyLost)
            )
        };
        let no_hardware = |doing| {
            matches!(
                hardware_error(NTE_NOT_SUPPORTED, doing),
                HardwareError::Unavailable(HardwareCause::NoHardware(_))
            )
        };
        for doing in [
            Doing::OpenProvider,
            Doing::ProbeP256,
            Doing::MakeKey,
            Doing::OpenKey,
            Doing::ExportKey,
            Doing::Sign,
            Doing::DeleteKey,
        ] {
            let names_a_key = matches!(
                doing,
                Doing::OpenKey | Doing::ExportKey | Doing::Sign | Doing::DeleteKey
            );
            assert_eq!(lost(doing), names_a_key, "{doing:?}");
            assert_eq!(no_hardware(doing), !names_a_key, "{doing:?}");
            for passing in [
                (NTE_BAD_KEYSET, !names_a_key),
                (NTE_NO_KEY, !names_a_key),
                (TPM_20_E_INTEGRITY, !names_a_key),
                (NTE_NOT_SUPPORTED, names_a_key),
            ]
            .into_iter()
            .filter_map(|(status, passes)| passes.then_some(status))
            {
                assert!(
                    matches!(hardware_error(passing, doing), HardwareError::Transient(_)),
                    "{passing} to {doing:?}"
                );
            }
        }
    }

    /// A signature CNG answers its handle is stale for is asked again of
    /// the key opened afresh, one it answers the TPM is busy for is asked
    /// again shortly, and any other failure is as it is anywhere else.
    #[test]
    fn a_signatures_failures_are_told_apart_by_what_helps() {
        for code in [0x8009_0026_u32, 0x8028_4004, 0x8028_4008] {
            assert!(
                matches!(handle_failure(status(code)), HandleFailure::HandleLost(_)),
                "{code:#x}"
            );
        }
        for code in [0x8028_0922_u32, 0x8028_090A, 0x8028_0902] {
            assert!(
                matches!(handle_failure(status(code)), HandleFailure::Busy(_)),
                "{code:#x}"
            );
        }
        assert!(matches!(
            handle_failure(status(0x8028_009F)),
            HandleFailure::Failed(HardwareError::PermanentRefusal(
                PermanentLossReason::WindowsKeyLost
            ))
        ));
        assert!(matches!(
            handle_failure(status(0x8028_0921)),
            HandleFailure::Failed(HardwareError::FixableBlock(HardwareCause::TpmLockout))
        ));
    }

    /// A store over a fake CNG, its keys signing as tests do.
    fn store_over(ncrypt: &'static FakeNCrypt) -> WindowsTpmKeyStore<FakeNCrypt> {
        WindowsTpmKeyStore::new(
            ncrypt,
            HardwareSigning {
                sign_timeout: std::time::Duration::from_secs(10),
                busy_backoff: std::time::Duration::from_millis(1),
            },
        )
    }

    /// The item a key ref names.
    fn item_named(key_ref: &HardwareKeyRef) -> ItemId {
        let HardwareKeyRef::WindowsTpm { item } = key_ref else {
            panic!("a Windows TPM key ref: {key_ref:?}");
        };
        *item
    }

    /// Asserts that `signature` is `public_key`'s ECDSA-P256-SHA256 signature
    /// of `message`.
    fn assert_fake_signed(public_key: &[u8], message: &[u8], signature: &[u8]) {
        ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_ASN1,
            &public_key[26..],
        )
        .verify(message, signature)
        .expect("the signature verifies under the key");
    }

    /// The hardware error a signature failed with.
    fn refused(error: &anyhow::Error) -> &HardwareError {
        error
            .chain()
            .find_map(|cause| cause.downcast_ref::<HardwareError>())
            .unwrap_or_else(|| panic!("a hardware error: {error:#}"))
    }

    /// A probe opens the Platform Crypto Provider and asks whether it makes
    /// P-256 keys, and frees what it opened, making nothing: a PC with no
    /// TPM 2.0, or a TPM 1.2, has none to keep a key in, a network logon is
    /// for its user to put right, and anything else may pass.
    #[test]
    fn a_probe_asks_the_provider_for_p256_keys_and_makes_nothing() {
        let ncrypt = FakeNCrypt::leaked();
        let store = store_over(ncrypt);
        assert_eq!(store.backend_name(), "TPM 2.0");
        assert_eq!(store.probe(), HardwareProbe::Available);
        assert_eq!(ncrypt.flags(), [(Call::IsAlgSupported, 0)]);

        ncrypt.fail_next(Call::OpenStorageProvider, NTE_DEVICE_NOT_READY);
        let HardwareProbe::Unavailable(HardwareCause::NoHardware(detail)) = store.probe() else {
            panic!("a PC with no TPM 2.0 has none");
        };
        assert!(
            detail.contains("NTE_DEVICE_NOT_READY (0x80090030)"),
            "{detail}"
        );
        ncrypt.fail_next(Call::IsAlgSupported, NTE_NOT_SUPPORTED);
        assert!(matches!(
            store.probe(),
            HardwareProbe::Unavailable(HardwareCause::NoHardware(_))
        ));
        ncrypt.fail_next(Call::OpenStorageProvider, ERROR_NO_SUCH_LOGON_SESSION);
        assert_eq!(
            store.probe(),
            HardwareProbe::FixableBlock(HardwareCause::WindowsNetworkLogon)
        );
        ncrypt.fail_next(Call::IsAlgSupported, SecurityStatus::of(0x8009_0001));
        assert!(matches!(store.probe(), HardwareProbe::Transient(_)));

        assert_eq!(ncrypt.open_handles(), 0, "every provider opened is freed");
        assert_eq!(ncrypt.bad_frees(), 0);
        for made in [
            Call::CreatePersistedKey,
            Call::FinalizeKey,
            Call::OpenKey,
            Call::DeleteKey,
        ] {
            assert_eq!(ncrypt.calls(made), 0, "{made:?}");
        }
    }

    /// A key made is the CurrentUser's, made silently and never over
    /// another, named for the item its key ref names; what signs with it
    /// signs a message's SHA-256 digest, in DER, and the key ref opens it
    /// again as the same key. Every handle is freed once nothing signs with
    /// the key.
    #[test]
    fn a_key_made_is_the_current_users_named_for_its_item_and_opens_again() {
        let ncrypt = FakeNCrypt::leaked();
        let store = store_over(ncrypt);
        let (key_ref, signer) = store.create("Shaman Server identity key").unwrap();
        let item = item_named(&key_ref);
        assert_eq!(ncrypt.kept(), [format!("ai.shaman.server-identity/{item}")]);

        let public_key = signer.public_key().to_vec();
        assert_eq!(public_key.len(), 91);
        let signature = signer.sign(b"message").unwrap();
        assert_fake_signed(&public_key, b"message", &signature);

        let opened = store.open(&key_ref).unwrap();
        assert_eq!(opened.public_key(), public_key);
        assert_fake_signed(&public_key, b"again", &opened.sign(b"again").unwrap());

        let (other, _) = store.create("Shaman Server identity key").unwrap();
        assert_ne!(
            item_named(&other),
            item,
            "each key is named for an item of its own"
        );

        drop((signer, opened));
        store.delete(&key_ref).unwrap();
        assert_eq!(ncrypt.open_handles(), 0, "every handle is freed");
        assert_eq!(ncrypt.bad_frees(), 0);
        assert_eq!(ncrypt.calls(Call::DeleteKey), 1);
        for (call, flags) in ncrypt.flags() {
            if call == Call::IsAlgSupported {
                continue;
            }
            assert_eq!(
                flags & NCRYPT_SILENT_FLAG,
                NCRYPT_SILENT_FLAG,
                "{call:?} is silent"
            );
            assert_eq!(
                flags & (NCRYPT_MACHINE_KEY_FLAG | NCRYPT_OVERWRITE_KEY_FLAG),
                0,
                "{call:?} makes no machine key, and replaces none"
            );
        }
    }

    /// A provider that refuses the silent flag to make a key with, as
    /// Windows documents none for it, is asked once more without; the key
    /// is finalized silently all the same. Any other refusal is not asked
    /// again.
    #[test]
    fn a_provider_refusing_to_make_a_key_silently_is_asked_without() {
        let ncrypt = FakeNCrypt::leaked();
        let store = store_over(ncrypt);
        ncrypt.refuse_silent_create();
        let (_, signer) = store.create("label").unwrap();
        let made = ncrypt
            .flags()
            .into_iter()
            .filter(|(call, _)| matches!(call, Call::CreatePersistedKey | Call::FinalizeKey))
            .collect::<Vec<_>>();
        assert_eq!(
            made,
            [
                (Call::CreatePersistedKey, NCRYPT_SILENT_FLAG),
                (Call::CreatePersistedKey, 0),
                (Call::FinalizeKey, NCRYPT_SILENT_FLAG),
            ]
        );
        drop(signer);

        let ncrypt = FakeNCrypt::leaked();
        let store = store_over(ncrypt);
        ncrypt.fail_next(Call::CreatePersistedKey, TPM_20_E_LOCKOUT);
        assert!(matches!(
            store.create("label"),
            Err(HardwareError::FixableBlock(HardwareCause::TpmLockout))
        ));
        assert_eq!(ncrypt.calls(Call::CreatePersistedKey), 1);
        assert_eq!(ncrypt.open_handles(), 0);
    }

    /// A key opened again, its handle stale, that is not the key it was,
    /// as one another program made by its name is, is refused for good:
    /// nothing signs with another key in its place.
    #[test]
    fn a_key_opened_again_as_another_is_refused_for_good() {
        let ncrypt = FakeNCrypt::leaked();
        let store = store_over(ncrypt);
        let (_, signer) = store.create("label").unwrap();
        ncrypt.replace_keys();
        ncrypt.invalidate_handles();
        assert!(matches!(
            refused(&signer.sign(b"message").unwrap_err()),
            HardwareError::PermanentRefusal(PermanentLossReason::FingerprintMismatch)
        ));
        assert_eq!(ncrypt.calls(Call::OpenKey), 1);
        drop(signer);
        assert_eq!(ncrypt.open_handles(), 0);
        assert_eq!(ncrypt.bad_frees(), 0);
    }

    /// A key CNG makes but does not finalize, or whose public key it does
    /// not give, is never answered, and nothing of it is kept; why is told
    /// by kind.
    #[test]
    fn a_key_made_but_never_answered_is_not_kept() {
        let ncrypt = FakeNCrypt::leaked();
        let store = store_over(ncrypt);
        ncrypt.fail_next(Call::FinalizeKey, TPM_20_E_LOCKOUT);
        assert!(matches!(
            store.create("label"),
            Err(HardwareError::FixableBlock(HardwareCause::TpmLockout))
        ));
        ncrypt.fail_next(Call::ExportKey, SecurityStatus::of(0x8009_0001));
        assert!(matches!(
            store.create("label"),
            Err(HardwareError::Transient(_))
        ));
        ncrypt.fail_next(Call::CreatePersistedKey, NTE_SILENT_CONTEXT);
        assert!(matches!(
            store.create("label"),
            Err(HardwareError::FixableBlock(
                HardwareCause::WindowsSilentContext
            ))
        ));
        assert!(ncrypt.kept().is_empty(), "nothing is kept");
        assert_eq!(ncrypt.open_handles(), 0);
        assert_eq!(ncrypt.bad_frees(), 0);
    }

    /// A key whose handle no longer reaches it, as after the machine slept
    /// or TPM Base Services restarted, is opened again once by its name,
    /// within the signature; stale again at once, the signature fails and
    /// may pass. The stale handles are freed as they are replaced.
    #[test]
    fn a_stale_handle_is_opened_again_once_by_the_keys_name() {
        let ncrypt = FakeNCrypt::leaked();
        let store = store_over(ncrypt);
        let (_, signer) = store.create("label").unwrap();
        let public_key = signer.public_key().to_vec();

        ncrypt.invalidate_handles();
        assert_fake_signed(&public_key, b"message", &signer.sign(b"message").unwrap());
        assert_eq!(ncrypt.calls(Call::OpenKey), 1, "opened again once");
        assert_eq!(ncrypt.open_handles(), 2, "the fresh provider and key alone");

        ncrypt.fail_next(Call::SignHash, TBS_E_SERVICE_NOT_RUNNING);
        ncrypt.fail_next(Call::SignHash, TBS_E_INVALID_CONTEXT);
        assert!(matches!(
            refused(&signer.sign(b"message").unwrap_err()),
            HardwareError::Transient(_)
        ));
        assert_eq!(ncrypt.calls(Call::OpenKey), 2);

        ncrypt.fail_next(Call::SignHash, TPM_20_E_RETRY);
        signer.sign(b"a busy TPM is asked again").unwrap();
        assert_eq!(
            ncrypt.calls(Call::OpenKey),
            2,
            "a busy TPM is not opened again"
        );

        drop(signer);
        assert_eq!(ncrypt.open_handles(), 0);
        assert_eq!(ncrypt.bad_frees(), 0);
    }

    /// A key deleted, or kept by a TPM since cleared, is lost for good, as
    /// it is when it was opened and then refused; deleting a key CNG no
    /// longer keeps is done already, and a delete CNG refuses fails as
    /// said. A key of another platform's hardware is refused for good.
    #[test]
    fn a_deleted_or_cleared_key_is_lost_for_good() {
        let ncrypt = FakeNCrypt::leaked();
        let store = store_over(ncrypt);
        let (key_ref, signer) = store.create("label").unwrap();
        drop(signer);
        store.delete(&key_ref).unwrap();
        assert!(ncrypt.kept().is_empty());
        assert!(matches!(
            store.open(&key_ref).err().unwrap(),
            HardwareError::PermanentRefusal(PermanentLossReason::WindowsKeyLost)
        ));
        store.delete(&key_ref).unwrap();

        let (key_ref, signer) = store.create("label").unwrap();
        ncrypt.clear();
        ncrypt.fail_next(Call::SignHash, TPM_20_E_INTEGRITY);
        assert!(matches!(
            refused(&signer.sign(b"message").unwrap_err()),
            HardwareError::PermanentRefusal(PermanentLossReason::WindowsKeyLost)
        ));
        assert!(matches!(
            store.open(&key_ref).err().unwrap(),
            HardwareError::PermanentRefusal(PermanentLossReason::WindowsKeyLost)
        ));
        drop(signer);

        let (key_ref, signer) = store.create("label").unwrap();
        drop(signer);
        ncrypt.fail_next(Call::DeleteKey, ERROR_NO_SUCH_LOGON_SESSION);
        assert!(matches!(
            store.delete(&key_ref),
            Err(HardwareError::FixableBlock(
                HardwareCause::WindowsNetworkLogon
            ))
        ));
        assert_eq!(ncrypt.kept().len(), 1, "the key is kept still");

        for foreign in [
            HardwareKeyRef::MacosSecureEnclave {
                item: ItemId::random(),
            },
            HardwareKeyRef::LinuxTpm {
                parent_srk: super::super::LinuxTpmParentSrk::TransientOwnerEccP256,
                private_blob: vec![1],
                public_blob: vec![2],
            },
        ] {
            assert!(matches!(
                store.open(&foreign).err().unwrap(),
                HardwareError::PermanentRefusal(PermanentLossReason::PlatformMismatch)
            ));
            assert!(matches!(
                store.delete(&foreign),
                Err(HardwareError::PermanentRefusal(
                    PermanentLossReason::PlatformMismatch
                ))
            ));
        }
        assert_eq!(ncrypt.open_handles(), 0);
        assert_eq!(ncrypt.bad_frees(), 0);
    }

    /// A public key blob is read as a P-256 point alone: one of another
    /// curve, or of another length, is refused.
    #[test]
    fn a_public_key_blob_is_read_only_as_a_p256_point() {
        let key = rcgen::KeyPair::generate().unwrap();
        let spki = rcgen::PublicKeyData::subject_public_key_info(&key);
        let blob = |magic: u32, length: u32, point: &[u8]| {
            let mut blob = magic.to_le_bytes().to_vec();
            blob.extend(length.to_le_bytes());
            blob.extend(point);
            blob
        };
        assert_eq!(
            spki_from_ecc_public_blob(&blob(0x3153_4345, 32, &spki[27..])).unwrap(),
            spki.as_slice()
        );
        for refused in [
            blob(0x3253_4345, 32, &spki[27..]),
            blob(0x3153_4345, 48, &spki[27..]),
            blob(0x3153_4345, 32, &spki[28..]),
            blob(0x3153_4345, 32, &[spki[27..].to_vec(), vec![0]].concat()),
            vec![0x45, 0x43, 0x53],
        ] {
            assert!(spki_from_ecc_public_blob(&refused).is_err(), "{refused:?}");
        }
    }

    /// The status a code is, as CNG answers it.
    fn status(code: u32) -> SecurityStatus {
        SecurityStatus(code.cast_signed())
    }

    // -----------------------------------------------------------------------
    // Post-quantum Windows IdentityBackend cross-platform tests (#1135)
    // -----------------------------------------------------------------------

    #[derive(Default)]
    struct FakeDpapiState {
        master_key: [u8; 32],
        protect_calls: usize,
        unprotect_calls: usize,
        failing_protect: VecDeque<Win32Error>,
        failing_unprotect: VecDeque<Win32Error>,
        override_unprotect: VecDeque<Vec<u8>>,
        descriptions: Vec<String>,
    }

    /// Deterministic in-memory stand-in for Windows DPAPI (`CryptProtectData` /
    /// `CryptUnprotectData` with `CRYPTPROTECT_UI_FORBIDDEN`): encrypts with a
    /// BLAKE3 XOF stream + keyed MAC bound to `entropy`, never stores plaintext
    /// in the protected blob, and supports fault injection for every Win32 error
    /// path.
    struct FakeDpapi(Mutex<FakeDpapiState>);

    impl FakeDpapi {
        const MAGIC: &'static [u8; 8] = b"SHDPAPI1";

        fn leaked() -> &'static Self {
            let mut key = [0u8; 32];
            ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut key).unwrap();
            Box::leak(Box::new(Self(Mutex::new(FakeDpapiState {
                master_key: key,
                ..Default::default()
            }))))
        }

        fn state(&self) -> std::sync::MutexGuard<'_, FakeDpapiState> {
            self.0.lock().unwrap()
        }

        fn fail_next_protect(&self, error: Win32Error) {
            self.state().failing_protect.push_back(error);
        }

        fn fail_next_unprotect(&self, error: Win32Error) {
            self.state().failing_unprotect.push_back(error);
        }

        fn override_next_unprotect(&self, plaintext: Vec<u8>) {
            self.state().override_unprotect.push_back(plaintext);
        }

        fn protect_calls(&self) -> usize {
            self.state().protect_calls
        }

        fn unprotect_calls(&self) -> usize {
            self.state().unprotect_calls
        }

        fn reset_counts(&self) {
            let mut state = self.state();
            state.protect_calls = 0;
            state.unprotect_calls = 0;
        }

        fn keystream(master_key: &[u8; 32], entropy: &[u8], len: usize) -> Vec<u8> {
            let mut hasher = blake3::Hasher::new_keyed(master_key);
            hasher.update(b"stream\0");
            hasher.update(entropy);
            let mut out = vec![0u8; len];
            hasher.finalize_xof().fill(&mut out);
            out
        }

        fn tag(master_key: &[u8; 32], entropy: &[u8], ciphertext: &[u8]) -> [u8; 32] {
            let mut hasher = blake3::Hasher::new_keyed(master_key);
            hasher.update(b"mac\0");
            hasher.update(&(entropy.len() as u32).to_le_bytes());
            hasher.update(entropy);
            hasher.update(ciphertext);
            *hasher.finalize().as_bytes()
        }
    }

    impl Dpapi for FakeDpapi {
        fn protect(
            &self,
            plaintext: &[u8],
            entropy: &[u8],
            description: &Wide,
        ) -> Result<Vec<u8>, Win32Error> {
            let mut state = self.state();
            state.protect_calls += 1;
            state.descriptions.push(description.text());
            if let Some(err) = state.failing_protect.pop_front() {
                return Err(err);
            }
            let stream = Self::keystream(&state.master_key, entropy, plaintext.len());
            let ciphertext: Vec<u8> = plaintext
                .iter()
                .zip(stream.iter())
                .map(|(p, k)| p ^ k)
                .collect();
            let mac = Self::tag(&state.master_key, entropy, &ciphertext);
            let mut blob = Vec::with_capacity(Self::MAGIC.len() + mac.len() + ciphertext.len());
            blob.extend_from_slice(Self::MAGIC);
            blob.extend_from_slice(&mac);
            blob.extend_from_slice(&ciphertext);
            Ok(blob)
        }

        fn unprotect(
            &self,
            protected: &[u8],
            entropy: &[u8],
        ) -> Result<Zeroizing<Vec<u8>>, Win32Error> {
            let mut state = self.state();
            state.unprotect_calls += 1;
            if let Some(err) = state.failing_unprotect.pop_front() {
                return Err(err);
            }
            if let Some(overridden) = state.override_unprotect.pop_front() {
                return Ok(Zeroizing::new(overridden));
            }
            if protected.len() < Self::MAGIC.len() + 32
                || &protected[..Self::MAGIC.len()] != Self::MAGIC
            {
                return Err(WIN32_ERROR_INVALID_DATA);
            }
            let mac = &protected[Self::MAGIC.len()..Self::MAGIC.len() + 32];
            let ciphertext = &protected[Self::MAGIC.len() + 32..];
            let expected = Self::tag(&state.master_key, entropy, ciphertext);
            if !bool::from(mac.ct_eq(&expected)) {
                return Err(WIN32_NTE_BAD_DATA);
            }
            let stream = Self::keystream(&state.master_key, entropy, ciphertext.len());
            let plaintext: Vec<u8> = ciphertext
                .iter()
                .zip(stream.iter())
                .map(|(c, k)| c ^ k)
                .collect();
            Ok(Zeroizing::new(plaintext))
        }
    }

    struct FakeClock(Mutex<Duration>);

    impl FakeClock {
        fn new() -> Arc<Self> {
            Arc::new(Self(Mutex::new(Duration::ZERO)))
        }

        fn advance(&self, delta: Duration) {
            *self.0.lock().unwrap() += delta;
        }
    }

    impl crate::serving::identity_custody::Clock for FakeClock {
        fn now(&self) -> Duration {
            *self.0.lock().unwrap()
        }
    }

    fn fast_signing() -> HardwareSigning {
        HardwareSigning {
            sign_timeout: Duration::from_secs(5),
            busy_backoff: Duration::from_millis(1),
        }
    }

    fn test_windows_custody(
        dir: &std::path::Path,
        ncrypt: &'static FakeNCrypt,
        dpapi: &'static FakeDpapi,
    ) -> crate::serving::identity_custody::IdentityCustody {
        use crate::serving::identity_custody::{IdentityCustody, IdentityCustodyConfig};
        let backend: Arc<dyn IdentityBackend> =
            Arc::new(WindowsIdentityBackend::new(ncrypt, dpapi, fast_signing()));
        IdentityCustody::new(IdentityCustodyConfig::new(
            dir.to_path_buf(),
            "test",
            true,
            backend,
        ))
    }

    fn test_windows_custody_with_clock(
        dir: &std::path::Path,
        ncrypt: &'static FakeNCrypt,
        dpapi: &'static FakeDpapi,
        clock: Arc<dyn crate::serving::identity_custody::Clock>,
    ) -> crate::serving::identity_custody::IdentityCustody {
        use crate::serving::identity_custody::{IdentityCustody, IdentityCustodyConfig};
        let backend: Arc<dyn IdentityBackend> =
            Arc::new(WindowsIdentityBackend::new(ncrypt, dpapi, fast_signing()));
        let mut cfg = IdentityCustodyConfig::new(dir.to_path_buf(), "test", true, backend);
        cfg.clock = clock;
        IdentityCustody::new(cfg)
    }

    /// Parses the 32-byte raw P-256 private scalar out of a SEC1 ECPrivateKey
    /// DER structure (`SEQUENCE { version INTEGER(1), privateKey OCTET STRING(32), ... }`).
    fn extract_sec1_p256_scalar(sec1_der: &[u8]) -> [u8; 32] {
        // Expect: 30 <len> 02 01 01 04 20 <32 scalar bytes> ...
        assert_eq!(sec1_der[0], 0x30, "SEC1 SEQUENCE tag");
        let idx = if sec1_der[1] & 0x80 == 0 {
            2
        } else {
            2 + usize::from(sec1_der[1] & 0x7f)
        };
        assert_eq!(
            &sec1_der[idx..idx + 3],
            &[0x02, 0x01, 0x01],
            "SEC1 version 1"
        );
        assert_eq!(
            &sec1_der[idx + 3..idx + 5],
            &[0x04, 0x20],
            "32-byte OCTET STRING"
        );
        sec1_der[idx + 5..idx + 37].try_into().unwrap()
    }

    #[test]
    fn pqdsa_public_blob_parser_enforces_magic_parameter_set_and_bounds() {
        let pk65 = [0x65u8; ML_DSA_65_PUBLIC_KEY_LEN];
        let pk87 = [0x87u8; ML_DSA_87_PUBLIC_KEY_LEN];

        let blob65 = build_pqdsa_public_blob("65", &pk65);
        assert_eq!(
            parse_mldsa_public_blob(&blob65, MlDsaParamSet::MlDsa65).unwrap(),
            pk65
        );
        let blob87 = build_pqdsa_public_blob("87", &pk87);
        assert_eq!(
            parse_mldsa_public_blob(&blob87, MlDsaParamSet::MlDsa87).unwrap(),
            pk87
        );

        // Parameter set mismatch (87 vs 65 and 65 vs 87 and 44) -> AlgorithmMismatch.
        assert!(matches!(
            parse_mldsa_public_blob(&blob87, MlDsaParamSet::MlDsa65),
            Err(PqdsaBlobError::AlgorithmMismatch(_))
        ));
        assert!(matches!(
            parse_mldsa_public_blob(&blob65, MlDsaParamSet::MlDsa87),
            Err(PqdsaBlobError::AlgorithmMismatch(_))
        ));
        let blob44 = build_pqdsa_public_blob("44", &[0x44u8; 1312]);
        assert!(matches!(
            parse_mldsa_public_blob(&blob44, MlDsaParamSet::MlDsa65),
            Err(PqdsaBlobError::AlgorithmMismatch(_))
        ));

        // Wrong magic -> AlgorithmMismatch.
        let mut wrong_magic = blob65.clone();
        wrong_magic[0..4].copy_from_slice(&P256_PUBLIC_MAGIC.to_le_bytes());
        assert!(matches!(
            parse_mldsa_public_blob(&wrong_magic, MlDsaParamSet::MlDsa65),
            Err(PqdsaBlobError::AlgorithmMismatch(_))
        ));

        // Truncated header, trailing byte, wrong cbKey, odd cbParameterSet, embedded NUL -> Corrupt.
        assert!(matches!(
            parse_mldsa_public_blob(&blob65[..8], MlDsaParamSet::MlDsa65),
            Err(PqdsaBlobError::Corrupt(_))
        ));
        let mut trailing = blob65.clone();
        trailing.push(0x00);
        assert!(matches!(
            parse_mldsa_public_blob(&trailing, MlDsaParamSet::MlDsa65),
            Err(PqdsaBlobError::Corrupt(_))
        ));
        let bad_key_len = build_pqdsa_public_blob("65", &[0x65u8; ML_DSA_65_PUBLIC_KEY_LEN - 1]);
        assert!(matches!(
            parse_mldsa_public_blob(&bad_key_len, MlDsaParamSet::MlDsa65),
            Err(PqdsaBlobError::Corrupt(_))
        ));
        let mut odd_param = Vec::new();
        odd_param.extend_from_slice(&ML_DSA_PUBLIC_MAGIC.to_le_bytes());
        odd_param.extend_from_slice(&3u32.to_le_bytes());
        odd_param.extend_from_slice(&(ML_DSA_65_PUBLIC_KEY_LEN as u32).to_le_bytes());
        odd_param.extend_from_slice(&[0x36, 0x00, 0x35]);
        odd_param.extend_from_slice(&pk65);
        assert!(matches!(
            parse_mldsa_public_blob(&odd_param, MlDsaParamSet::MlDsa65),
            Err(PqdsaBlobError::Corrupt(_))
        ));
        let mut embedded_nul = Vec::new();
        let raw_param: Vec<u8> = [b'6' as u16, 0, b'5' as u16, 0]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        embedded_nul.extend_from_slice(&ML_DSA_PUBLIC_MAGIC.to_le_bytes());
        embedded_nul.extend_from_slice(&(raw_param.len() as u32).to_le_bytes());
        embedded_nul.extend_from_slice(&(ML_DSA_65_PUBLIC_KEY_LEN as u32).to_le_bytes());
        embedded_nul.extend_from_slice(&raw_param);
        embedded_nul.extend_from_slice(&pk65);
        assert!(matches!(
            parse_mldsa_public_blob(&embedded_nul, MlDsaParamSet::MlDsa65),
            Err(PqdsaBlobError::Corrupt(_))
        ));
    }

    #[test]
    fn structured_pcp_ksp_and_dpapi_error_classification_covers_every_kind() {
        use super::super::assert_lowercase_domain_terms;

        // PCP probe classifications.
        for code in [NTE_DEVICE_NOT_READY, TBS_E_TPM_NOT_FOUND, NTE_NOT_SUPPORTED] {
            let res = pcp_probe_error(code, Doing::ProbeP256);
            match res {
                CapabilityProbeResult::ConfirmedUnsupported {
                    reason,
                    detail,
                    remedy,
                } => {
                    assert_eq!(reason, UnsupportedReason::NoHardware);
                    assert_lowercase_domain_terms(&detail);
                    if let Some(rem) = remedy {
                        assert_lowercase_domain_terms(&rem);
                    }
                }
                other => panic!("expected ConfirmedUnsupported for {code}, got {other:?}"),
            }
        }
        for (code, expected) in [
            (ERROR_NO_SUCH_LOGON_SESSION, CustodyBlockCause::NetworkLogon),
            (
                NTE_SILENT_CONTEXT,
                CustodyBlockCause::InteractivePromptRequired,
            ),
            (TPM_20_E_LOCKOUT, CustodyBlockCause::TpmLockout),
            (TPM_20_E_RETRY, CustodyBlockCause::Busy),
            (NTE_PERM, CustodyBlockCause::PermissionDenied),
            (E_ACCESSDENIED, CustodyBlockCause::PermissionDenied),
            (status(0x8009_DEAD), CustodyBlockCause::UnknownSupport),
        ] {
            match pcp_probe_error(code, Doing::OpenProvider) {
                CapabilityProbeResult::Blocked {
                    cause,
                    detail,
                    remediation,
                } => {
                    assert_eq!(cause, expected, "PCP probe {code}");
                    assert_lowercase_domain_terms(&detail);
                    assert_lowercase_domain_terms(&remediation);
                }
                other => panic!("expected Blocked for {code}, got {other:?}"),
            }
        }

        // PCP backend open classifications: absent TPM is TemporarilyMissingDevice (NOT permanent),
        // erased key is KeyErased, cleared TPM is HardwareRefusal.
        assert!(matches!(
            pcp_backend_error(NTE_DEVICE_NOT_READY, Doing::OpenKey),
            BackendError::Blocked {
                cause: CustodyBlockCause::TemporarilyMissingDevice,
                ..
            }
        ));
        assert!(matches!(
            pcp_backend_error(NTE_NOT_SUPPORTED, Doing::OpenKey),
            BackendError::Blocked {
                cause: CustodyBlockCause::OsSupportLost,
                ..
            }
        ));
        assert!(matches!(
            pcp_backend_error(NTE_BAD_KEYSET, Doing::OpenKey),
            BackendError::Permanent {
                cause: PermanentLossCause::KeyErased,
                ..
            }
        ));
        assert!(matches!(
            pcp_backend_error(TPM_20_E_INTEGRITY, Doing::OpenKey),
            BackendError::Permanent {
                cause: PermanentLossCause::HardwareRefusal,
                ..
            }
        ));

        // KSP unsupported predicate: ONLY NTE_NOT_SUPPORTED / NTE_BAD_ALGID on probe/create/sign.
        assert!(is_ksp_ml_dsa_unsupported(
            NTE_NOT_SUPPORTED,
            KspDoing::ProbeMlDsa
        ));
        assert!(is_ksp_ml_dsa_unsupported(
            NTE_BAD_ALGID,
            KspDoing::SetParameterSet
        ));
        assert!(!is_ksp_ml_dsa_unsupported(
            ERROR_NO_SUCH_LOGON_SESSION,
            KspDoing::ProbeMlDsa
        ));
        assert!(!is_ksp_ml_dsa_unsupported(
            NTE_SILENT_CONTEXT,
            KspDoing::MakeKey
        ));
        assert!(!is_ksp_ml_dsa_unsupported(
            NTE_NOT_SUPPORTED,
            KspDoing::OpenKey
        ));
        assert!(!is_ksp_ml_dsa_unsupported(
            NTE_NOT_SUPPORTED,
            KspDoing::SetExportPolicy
        ));

        // KSP backend open classifications.
        assert!(matches!(
            ksp_backend_error(NTE_NOT_SUPPORTED, KspDoing::ProbeMlDsa),
            BackendError::Blocked {
                cause: CustodyBlockCause::OsSupportLost,
                ..
            }
        ));
        assert!(matches!(
            ksp_backend_error(NTE_BAD_KEYSET, KspDoing::OpenKey),
            BackendError::Permanent {
                cause: PermanentLossCause::KeyErased,
                ..
            }
        ));
        assert!(matches!(
            ksp_backend_error(NTE_BAD_DATA, KspDoing::OpenKey),
            BackendError::Permanent {
                cause: PermanentLossCause::CorruptMaterial,
                ..
            }
        ));
        assert!(matches!(
            ksp_backend_error(NTE_BAD_TYPE, KspDoing::ExportKey),
            BackendError::Permanent {
                cause: PermanentLossCause::AlgorithmMismatch,
                ..
            }
        ));
        assert!(matches!(
            ksp_backend_error(NTE_BAD_KEY_STATE, KspDoing::OpenKey),
            BackendError::Blocked {
                cause: CustodyBlockCause::StoreLocked,
                ..
            }
        ));

        // DPAPI classifications: corrupt blob is Permanent ONLY on UnprotectExisting;
        // locked logon / NTE_BAD_KEY_STATE is Blocked.
        for corrupt in [
            WIN32_ERROR_INVALID_DATA,
            WIN32_HRESULT_INVALID_DATA,
            WIN32_NTE_BAD_DATA,
            WIN32_ERROR_DECRYPTION_FAILED,
            WIN32_CRYPT_E_ASN1_CORRUPT,
            WIN32_CRYPT_E_ASN1_BADTAG,
            WIN32_CRYPT_E_ASN1_EOD,
        ] {
            assert!(
                matches!(
                    dpapi_backend_error(corrupt, DpapiDoing::UnprotectExisting),
                    BackendError::Permanent {
                        cause: PermanentLossCause::CorruptMaterial,
                        ..
                    }
                ),
                "DPAPI unprotect {corrupt}"
            );
            assert!(
                matches!(
                    dpapi_probe_error(corrupt, DpapiDoing::ProbeUnprotect),
                    CapabilityProbeResult::Blocked {
                        cause: CustodyBlockCause::UnknownSupport,
                        ..
                    }
                ),
                "DPAPI probe {corrupt}"
            );
        }
        for (err, expected) in [
            (
                WIN32_ERROR_NO_SUCH_LOGON_SESSION,
                CustodyBlockCause::NetworkLogon,
            ),
            (
                WIN32_HRESULT_NO_SUCH_LOGON_SESSION,
                CustodyBlockCause::NetworkLogon,
            ),
            (WIN32_ERROR_NOT_LOGGED_ON, CustodyBlockCause::NetworkLogon),
            (WIN32_ERROR_LOGON_FAILURE, CustodyBlockCause::NetworkLogon),
            (WIN32_NTE_BAD_KEY_STATE, CustodyBlockCause::StoreLocked),
            (
                WIN32_NTE_SILENT_CONTEXT,
                CustodyBlockCause::InteractivePromptRequired,
            ),
            (
                WIN32_ERROR_ACCESS_DENIED,
                CustodyBlockCause::PermissionDenied,
            ),
        ] {
            match dpapi_backend_error(err, DpapiDoing::UnprotectExisting) {
                BackendError::Blocked {
                    cause,
                    detail,
                    remediation,
                } => {
                    assert_eq!(cause, expected, "DPAPI backend {err}");
                    assert_lowercase_domain_terms(&detail);
                    assert_lowercase_domain_terms(&remediation);
                }
                other => panic!("expected Blocked for {err}, got {other:?}"),
            }
        }
    }

    #[test]
    fn windows_backend_defers_native_tpm_mldsa_without_touching_hardware() {
        use crate::serving::{
            identity_custody::{ProbeCancellation, ProbeOutcome},
            identity_selection::{
                IdentityBuildKind, IdentityControls, InteractionMode, StrategyControl,
            },
        };

        let dir = tempfile::tempdir().unwrap();
        let ncrypt = FakeNCrypt::leaked();
        let dpapi = FakeDpapi::leaked();
        let backend = WindowsIdentityBackend::new(ncrypt, dpapi, fast_signing());

        // Direct create of hardware ML-DSA-87 / ML-DSA-65 is rejected without calling CNG.
        for target in [
            BackendCreateTarget::HardwareMlDsa87,
            BackendCreateTarget::HardwareMlDsa65,
        ] {
            assert!(matches!(
                backend.create(target, "test"),
                Err(BackendError::Unsupported { .. })
            ));
        }
        assert_eq!(ncrypt.total_calls(), 0);
        assert_eq!(dpapi.protect_calls(), 0);

        // Explicit `--identity hardware` probe defers both 87 and 65 without touching CNG.
        let custody = test_windows_custody(dir.path(), ncrypt, dpapi);
        let controls = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: Some(StrategyControl::Hardware),
            software_store: None,
            interaction: InteractionMode::Unattended,
        };
        let ProbeOutcome::Completed(report) =
            custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected completed probe");
        };
        assert!(matches!(
            report.capabilities.hardware_87,
            Some(CapabilityProbeResult::ConfirmedUnsupported {
                reason: UnsupportedReason::DeferredPlatformSupport,
                ..
            })
        ));
        assert!(matches!(
            report.capabilities.hardware_65,
            Some(CapabilityProbeResult::ConfirmedUnsupported {
                reason: UnsupportedReason::DeferredPlatformSupport,
                ..
            })
        ));
        assert_eq!(
            ncrypt.total_calls(),
            0,
            "deferred TPM ML-DSA never touches CNG"
        );
        assert_eq!(dpapi.protect_calls(), 0);
    }

    #[test]
    fn windows_probe_prefers_ksp_descends_to_dpapi_only_on_confirmed_unsupported() {
        use crate::serving::{
            identity_custody::{ProbeCancellation, ProbeOutcome},
            identity_selection::{IdentityBuildKind, IdentityControls, InteractionMode},
        };

        // Case 1: TPM + Software KSP ML-DSA-65 available -> ephemeral probe only,
        // zero persisted keys, zero leaked handles, zero DPAPI calls.
        let dir = tempfile::tempdir().unwrap();
        let ncrypt = FakeNCrypt::leaked();
        let dpapi = FakeDpapi::leaked();
        let custody = test_windows_custody(dir.path(), ncrypt, dpapi);
        let controls = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Interactive,
        };
        let ProbeOutcome::Completed(report) =
            custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected completed probe");
        };
        assert_eq!(
            report.capabilities.hybrid,
            Some(CapabilityProbeResult::Available {
                storage_label: WINDOWS_HYBRID_KSP_LABEL.to_owned(),
            })
        );
        assert_eq!(
            ncrypt.total_kept(),
            0,
            "ephemeral probe leaves no persisted keys"
        );
        assert_eq!(ncrypt.open_handles(), 0, "every probe handle is freed");
        assert_eq!(ncrypt.bad_frees(), 0);
        assert_eq!(
            dpapi.protect_calls(),
            0,
            "DPAPI untouched when KSP supports ML-DSA"
        );

        // Case 2: Software KSP returns NTE_NOT_SUPPORTED for ML-DSA -> descends cleanly to DPAPI.
        let ncrypt2 = FakeNCrypt::leaked();
        ncrypt2.set_ksp_ml_dsa_support(false);
        let dpapi2 = FakeDpapi::leaked();
        let custody2 = test_windows_custody(dir.path(), ncrypt2, dpapi2);
        let ProbeOutcome::Completed(report2) =
            custody2.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected completed probe");
        };
        assert_eq!(
            report2.capabilities.hybrid,
            Some(CapabilityProbeResult::Available {
                storage_label: WINDOWS_HYBRID_DPAPI_LABEL.to_owned(),
            })
        );
        assert_eq!(
            report2.capabilities.software_system,
            Some(CapabilityProbeResult::Available {
                storage_label: WINDOWS_DPAPI_LABEL.to_owned(),
            })
        );
        assert_eq!(ncrypt2.total_kept(), 0);
        assert_eq!(ncrypt2.open_handles(), 0);
        assert_eq!(
            dpapi2.protect_calls(),
            2,
            "interactive probe exercises DPAPI for both hybrid and software-system"
        );
        assert_eq!(dpapi2.unprotect_calls(), 2);

        // Case 3: Software KSP supports "ML-DSA" generally but rejects parameter set "65"
        // with NTE_NOT_SUPPORTED -> confirmed unsupported -> descends cleanly to DPAPI.
        let ncrypt3 = FakeNCrypt::leaked();
        ncrypt3.set_ksp_param_set_support(false, true);
        let dpapi3 = FakeDpapi::leaked();
        let custody3 = test_windows_custody(dir.path(), ncrypt3, dpapi3);
        let ProbeOutcome::Completed(report3) =
            custody3.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected completed probe");
        };
        assert_eq!(
            report3.capabilities.hybrid,
            Some(CapabilityProbeResult::Available {
                storage_label: WINDOWS_HYBRID_DPAPI_LABEL.to_owned(),
            })
        );
        assert_eq!(ncrypt3.total_kept(), 0);
        assert_eq!(ncrypt3.open_handles(), 0);
    }

    #[test]
    fn windows_probe_absent_tpm_descends_to_software_order_without_plaintext_hybrid() {
        use crate::serving::{
            identity_custody::{ProbeCancellation, ProbeOutcome},
            identity_selection::{IdentityBuildKind, IdentityControls, InteractionMode},
        };

        let dir = tempfile::tempdir().unwrap();
        let controls = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Interactive,
        };

        // Absent TPM + Software KSP ML-DSA-87 available -> hybrid is ConfirmedUnsupported(NoHardware),
        // software_system reports Software KSP.
        let ncrypt = FakeNCrypt::leaked();
        ncrypt.fail_next_on(
            ProviderKind::Platform,
            Call::OpenStorageProvider,
            NTE_DEVICE_NOT_READY,
        );
        let dpapi = FakeDpapi::leaked();
        let custody = test_windows_custody(dir.path(), ncrypt, dpapi);
        let ProbeOutcome::Completed(report) =
            custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected completed probe");
        };
        assert!(matches!(
            report.capabilities.hybrid,
            Some(CapabilityProbeResult::ConfirmedUnsupported {
                reason: UnsupportedReason::NoHardware,
                ..
            })
        ));
        assert_eq!(
            report.capabilities.software_system,
            Some(CapabilityProbeResult::Available {
                storage_label: WINDOWS_SOFTWARE_KSP_LABEL.to_owned(),
            })
        );
        assert_eq!(dpapi.protect_calls(), 0);
        assert_eq!(ncrypt.open_handles(), 0);

        // Absent TPM + Software KSP without ML-DSA -> descends to DPAPI ML-DSA-87.
        let ncrypt2 = FakeNCrypt::leaked();
        ncrypt2.fail_next_on(
            ProviderKind::Platform,
            Call::OpenStorageProvider,
            TBS_E_TPM_NOT_FOUND,
        );
        ncrypt2.set_ksp_ml_dsa_support(false);
        let dpapi2 = FakeDpapi::leaked();
        let custody2 = test_windows_custody(dir.path(), ncrypt2, dpapi2);
        let ProbeOutcome::Completed(report2) =
            custody2.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected completed probe");
        };
        assert!(matches!(
            report2.capabilities.hybrid,
            Some(CapabilityProbeResult::ConfirmedUnsupported {
                reason: UnsupportedReason::NoHardware,
                ..
            })
        ));
        assert_eq!(
            report2.capabilities.software_system,
            Some(CapabilityProbeResult::Available {
                storage_label: WINDOWS_DPAPI_LABEL.to_owned(),
            })
        );
        assert_eq!(dpapi2.protect_calls(), 1);
        assert_eq!(dpapi2.unprotect_calls(), 1);
        assert_eq!(ncrypt2.open_handles(), 0);
    }

    #[test]
    fn windows_probe_blocks_without_weak_fallback_on_locks_ambiguity_timeout_and_cancel() {
        use crate::serving::{
            identity_custody::{PROBE_TOTAL_BUDGET, ProbeCancellation, ProbeOutcome},
            identity_selection::{IdentityBuildKind, IdentityControls, InteractionMode},
        };

        let dir = tempfile::tempdir().unwrap();
        let controls = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Interactive,
        };

        // 1. TPM network logon blocks -> NEVER descends to software.
        let ncrypt = FakeNCrypt::leaked();
        ncrypt.fail_next_on(
            ProviderKind::Platform,
            Call::OpenStorageProvider,
            ERROR_NO_SUCH_LOGON_SESSION,
        );
        let dpapi = FakeDpapi::leaked();
        let custody = test_windows_custody(dir.path(), ncrypt, dpapi);
        let ProbeOutcome::Completed(report) =
            custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected completed probe");
        };
        assert!(matches!(
            report.capabilities.hybrid,
            Some(CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::NetworkLogon,
                ..
            })
        ));
        assert!(
            report.capabilities.software_system.is_none(),
            "blocked TPM probe must not cascade to software"
        );
        assert_eq!(dpapi.protect_calls(), 0);

        // 2. Software KSP ambiguous error during hybrid probe -> Blocked (NO fallback to DPAPI!).
        let ncrypt2 = FakeNCrypt::leaked();
        ncrypt2.fail_next_on(
            ProviderKind::SoftwareKsp,
            Call::IsAlgSupported,
            status(0x8009_0020), // NTE_FAIL
        );
        let dpapi2 = FakeDpapi::leaked();
        let custody2 = test_windows_custody(dir.path(), ncrypt2, dpapi2);
        let ProbeOutcome::Completed(report2) =
            custody2.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected completed probe");
        };
        assert!(matches!(
            report2.capabilities.hybrid,
            Some(CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                ..
            })
        ));
        assert_eq!(
            dpapi2.protect_calls(),
            0,
            "ambiguous KSP error must NOT fall back to DPAPI"
        );

        // 3. Software KSP locked logon during hybrid probe -> Blocked (NO fallback to DPAPI!).
        let ncrypt3 = FakeNCrypt::leaked();
        ncrypt3.fail_next_on(
            ProviderKind::SoftwareKsp,
            Call::FinalizeKey,
            ERROR_NO_SUCH_LOGON_SESSION,
        );
        let dpapi3 = FakeDpapi::leaked();
        let custody3 = test_windows_custody(dir.path(), ncrypt3, dpapi3);
        let ProbeOutcome::Completed(report3) =
            custody3.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected completed probe");
        };
        assert!(matches!(
            report3.capabilities.hybrid,
            Some(CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::NetworkLogon,
                ..
            })
        ));
        assert_eq!(dpapi3.protect_calls(), 0);

        // 4. DPAPI locked (NTE_BAD_KEY_STATE) when KSP lacks ML-DSA -> Blocked (NO plaintext!).
        let ncrypt4 = FakeNCrypt::leaked();
        ncrypt4.set_ksp_ml_dsa_support(false);
        let dpapi4 = FakeDpapi::leaked();
        dpapi4.fail_next_protect(WIN32_NTE_BAD_KEY_STATE);
        let custody4 = test_windows_custody(dir.path(), ncrypt4, dpapi4);
        let ProbeOutcome::Completed(report4) =
            custody4.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected completed probe");
        };
        assert!(matches!(
            report4.capabilities.hybrid,
            Some(CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::StoreLocked,
                ..
            })
        ));
        assert!(report4.capabilities.software_system.is_none());

        // 5. Probe timeout (clock past 10s budget) -> TimedOut, zero keys created.
        let ncrypt5 = FakeNCrypt::leaked();
        let dpapi5 = FakeDpapi::leaked();
        let clock = FakeClock::new();
        let custody5 = test_windows_custody_with_clock(dir.path(), ncrypt5, dpapi5, clock.clone());
        let mut saw_progress = false;
        let ProbeOutcome::Completed(report5) =
            custody5.probe(&controls, &ProbeCancellation::new(), &mut |_| {
                if !saw_progress {
                    saw_progress = true;
                    clock.advance(PROBE_TOTAL_BUDGET);
                }
            })
        else {
            panic!("expected timed out probe");
        };
        assert!(report5.timed_out);
        assert_eq!(ncrypt5.total_kept(), 0);

        // 6. Cooperative cancellation -> Cancelled, zero keys created.
        let ncrypt6 = FakeNCrypt::leaked();
        let dpapi6 = FakeDpapi::leaked();
        let custody6 = test_windows_custody(dir.path(), ncrypt6, dpapi6);
        let cancel = ProbeCancellation::new();
        cancel.cancel();
        let outcome6 = custody6.probe(&controls, &cancel, &mut |_| {});
        assert!(matches!(outcome6, ProbeOutcome::Cancelled { .. }));
        assert_eq!(ncrypt6.total_calls(), 0);
    }

    #[test]
    fn windows_hybrid_ksp_lifecycle_restart_and_independent_signature_verification() {
        use crate::serving::{
            identity_custody::{InstallMode, PrepareRequest},
            identity_selection::SelectedTarget,
        };

        let dir = tempfile::tempdir().unwrap();
        let ncrypt = FakeNCrypt::leaked();
        let dpapi = FakeDpapi::leaked();
        let custody = test_windows_custody(dir.path(), ncrypt, dpapi);

        let prepared = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        assert!(matches!(
            prepared.marker().storage,
            StorageReference::WindowsHybrid {
                ml_dsa_65: WindowsSoftwareRef::SoftwareKsp { .. },
                ..
            }
        ));
        let verified = custody.verify(prepared).unwrap();
        let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
        let fp = installed.loaded.fingerprint();
        let canonical = installed.loaded.identity().clone();

        // Drop everything to simulate server restart.
        drop(installed);
        drop(custody);
        assert_eq!(
            ncrypt.open_handles(),
            0,
            "all CNG handles closed on shutdown"
        );
        assert_eq!(ncrypt.bad_frees(), 0);
        assert_eq!(ncrypt.kept_in(ProviderKind::Platform).len(), 1);
        assert_eq!(ncrypt.kept_in(ProviderKind::SoftwareKsp).len(), 1);
        assert_eq!(dpapi.protect_calls(), 0);

        // Reload from server-identity.json after restart.
        let restarted = test_windows_custody(dir.path(), ncrypt, dpapi);
        let loaded = restarted.load().unwrap();
        assert_eq!(loaded.fingerprint(), fp);
        assert_eq!(loaded.identity(), &canonical);
        assert_eq!(
            loaded.marker.display_summary(),
            "Split between the TPM and Windows Software Key Storage Provider (P-256 with ML-DSA-65)"
        );

        // Verify signatures over independent messages (ordinary + relay proof wire format).
        let relay_msg = shaman_relay_protocol::proof_message(
            "https://relay.example.com",
            &[0x5Au8; 32],
            loaded.identity().as_bytes(),
        );
        for msg in [b"restart-check-1".as_slice(), b"", relay_msg.as_slice()] {
            let sig = loaded.signer.sign(msg).unwrap();
            assert_eq!(loaded.identity().verify(msg, &sig), Ok(()));

            // Independently verify the P-256 ECDSA tail with ring over RFC 10073 M'.
            let shaman_identity::PublicKeyMaterial::Composite {
                p256_uncompressed, ..
            } = loaded.identity().public_key_material()
            else {
                panic!("expected composite public key");
            };
            let m_prime = composite_message_representative(msg);
            ring::signature::UnparsedPublicKey::new(
                &ring::signature::ECDSA_P256_SHA256_ASN1,
                p256_uncompressed,
            )
            .verify(&m_prime, &sig[ML_DSA_65_SIGNATURE_LEN..])
            .expect("P-256 ECDSA half verifies independently with ring");

            // Flipping 1 bit in EITHER half MUST fail verification.
            let mut bad_mldsa = sig.clone();
            bad_mldsa[0] ^= 0x01;
            assert!(loaded.identity().verify(msg, &bad_mldsa).is_err());
            let mut bad_p256 = sig.clone();
            let last = bad_p256.len() - 1;
            bad_p256[last] ^= 0x01;
            assert!(loaded.identity().verify(msg, &bad_p256).is_err());
        }

        // Verify CNG security invariants: silent, unelevated (no machine key, no overwrite),
        // non-exportable KSP policy, and PQDSA padding flag on context-bound ML-DSA-65 signs.
        for (provider, prop, value, flags) in ncrypt.properties_set() {
            if provider == ProviderKind::SoftwareKsp && prop == EXPORT_POLICY_PROPERTY {
                assert_eq!(value, 0u32.to_le_bytes());
                assert_ne!(flags & NCRYPT_PERSIST_FLAG, 0);
            }
        }
        assert!(
            ncrypt
                .pqdsa_signs()
                .iter()
                .all(|(ctx, flags)| ctx.as_slice() == COMPOSITE_LABEL
                    && (flags & NCRYPT_PAD_PQDSA_FLAG != 0)
                    && (flags & NCRYPT_SILENT_FLAG != 0))
        );
        for (call, flags) in ncrypt.flags() {
            if matches!(
                call,
                Call::CreatePersistedKey
                    | Call::FinalizeKey
                    | Call::OpenKey
                    | Call::ExportKey
                    | Call::DeleteKey
            ) {
                assert_eq!(flags & NCRYPT_SILENT_FLAG, NCRYPT_SILENT_FLAG, "{call:?}");
                assert_eq!(
                    flags & (NCRYPT_MACHINE_KEY_FLAG | NCRYPT_OVERWRITE_KEY_FLAG),
                    0,
                    "{call:?}"
                );
            }
        }

        drop(loaded);
        drop(restarted);
        assert_eq!(ncrypt.open_handles(), 0);
        assert_eq!(ncrypt.bad_frees(), 0);
    }

    #[test]
    fn windows_hybrid_dpapi_lifecycle_restart_unprotects_once_and_never_stores_plaintext() {
        use crate::serving::{
            identity_custody::{IDENTITY_MARKER_FILE, InstallMode, PrepareRequest},
            identity_selection::SelectedTarget,
        };

        let dir = tempfile::tempdir().unwrap();
        let ncrypt = FakeNCrypt::leaked();
        ncrypt.set_ksp_ml_dsa_support(false);
        let dpapi = FakeDpapi::leaked();
        let custody = test_windows_custody(dir.path(), ncrypt, dpapi);

        let prepared = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let protected_blob = match &prepared.marker().storage {
            StorageReference::WindowsHybrid {
                ml_dsa_65: WindowsSoftwareRef::DpapiSeed { protected_seed },
                ..
            } => protected_seed.clone(),
            other => panic!("expected WindowsHybrid DpapiSeed, got {other:?}"),
        };
        let verified = custody.verify(prepared).unwrap();
        let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
        let fp = installed.loaded.fingerprint();

        // Confirm no plaintext seed file was written anywhere in data_dir.
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![IDENTITY_MARKER_FILE.to_owned()]);
        // Confirm the DPAPI blob does NOT contain the raw unprotected seed bytes.
        let raw_seed = dpapi
            .unprotect(&protected_blob, DPAPI_ENTROPY_ML_DSA_65)
            .unwrap();
        assert!(
            !protected_blob
                .windows(raw_seed.len())
                .any(|w| w == raw_seed.as_slice()),
            "DPAPI blob must not contain plaintext seed"
        );

        drop(installed);
        drop(custody);
        assert_eq!(ncrypt.open_handles(), 0);
        dpapi.reset_counts();

        // Restart and reload: DPAPI unprotect is called ONCE on load and NEVER during signing.
        let restarted = test_windows_custody(dir.path(), ncrypt, dpapi);
        let loaded = restarted.load().unwrap();
        assert_eq!(loaded.fingerprint(), fp);
        assert_eq!(dpapi.unprotect_calls(), 1, "unprotect seed once on load");
        assert_eq!(
            loaded.marker.display_summary(),
            "Split between the TPM and Windows DPAPI storage (P-256 with ML-DSA-65)"
        );

        for i in 0..3u8 {
            let msg = [i; 48];
            let sig = loaded.signer.sign(&msg).unwrap();
            assert_eq!(loaded.identity().verify(&msg, &sig), Ok(()));
        }
        assert_eq!(
            dpapi.unprotect_calls(),
            1,
            "signing reuses in-memory key without re-calling DPAPI"
        );

        drop(loaded);
        drop(restarted);
        assert_eq!(ncrypt.open_handles(), 0);
        assert_eq!(ncrypt.bad_frees(), 0);
    }

    #[test]
    fn windows_hybrid_matches_rfc10073_independent_vector_after_restart_for_ksp_and_dpapi() {
        use crate::serving::identity_marker::IdentityMarker;
        use base64::Engine as _;

        #[derive(serde::Deserialize)]
        struct Vectors {
            rfc10073: Rfc10073,
        }
        #[derive(serde::Deserialize)]
        struct Rfc10073 {
            m_b64: String,
            pk_b64: String,
            sk_b64: String,
            s_b64: String,
        }

        let vectors: Vectors = serde_json::from_str(include_str!(
            "../../../crates/shaman-identity/tests/fixtures/rfc_vectors.json"
        ))
        .unwrap();
        let b64 = base64::engine::general_purpose::STANDARD;
        let msg = b64.decode(&vectors.rfc10073.m_b64).unwrap();
        let pk_raw = b64.decode(&vectors.rfc10073.pk_b64).unwrap();
        let sk_raw = b64.decode(&vectors.rfc10073.sk_b64).unwrap();
        let ref_sig = b64.decode(&vectors.rfc10073.s_b64).unwrap();

        let mldsa_seed: [u8; ML_DSA_SEED_LEN] = sk_raw[..32].try_into().unwrap();
        let p256_scalar = extract_sec1_p256_scalar(&sk_raw[32..]);
        let (qx, qy) = fake_p256::public_xy(&p256_scalar);
        let p256_pk = P256PublicKey::from_spki_der(&p256_spki_from_xy(&qx, &qy)).unwrap();
        let expected_identity = CanonicalIdentity::hybrid(
            pk_raw[..ML_DSA_65_PUBLIC_KEY_LEN].try_into().unwrap(),
            p256_pk,
        );
        let expected_fp = expected_identity.fingerprint();

        // Exercise BOTH Windows hybrid storage modes (SoftwareKsp and DpapiSeed)
        // against the exact RFC 10073 vector across a persisted marker restart.
        for use_ksp in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let ncrypt = FakeNCrypt::leaked();
            let dpapi = FakeDpapi::leaked();
            let p256_item = ItemId::random();
            ncrypt.insert_key(
                ProviderKind::Platform,
                &key_name(&p256_item),
                FakeKeyMaterial::P256(p256_scalar),
            );
            let ml_dsa_65_ref = if use_ksp {
                let ksp_item = ItemId::random();
                ncrypt.insert_key(
                    ProviderKind::SoftwareKsp,
                    &key_name(&ksp_item),
                    FakeKeyMaterial::MlDsa65(mldsa_seed),
                );
                WindowsSoftwareRef::SoftwareKsp { item: ksp_item }
            } else {
                ncrypt.set_ksp_ml_dsa_support(false);
                let protected_seed = dpapi
                    .protect(
                        &mldsa_seed,
                        DPAPI_ENTROPY_ML_DSA_65,
                        &Wide::new(DPAPI_DESCR_ML_DSA_65),
                    )
                    .unwrap();
                WindowsSoftwareRef::DpapiSeed { protected_seed }
            };

            let marker = IdentityMarker::new(
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                expected_fp,
                StorageReference::WindowsHybrid {
                    p256_tpm_item: p256_item,
                    ml_dsa_65: ml_dsa_65_ref,
                },
            )
            .unwrap();
            std::fs::write(
                dir.path()
                    .join(crate::serving::identity_custody::IDENTITY_MARKER_FILE),
                marker.to_json_bytes().unwrap(),
            )
            .unwrap();

            // Fresh custody instance simulating restart.
            let custody = test_windows_custody(dir.path(), ncrypt, dpapi);
            let loaded = custody.load().unwrap();
            assert_eq!(loaded.identity(), &expected_identity, "use_ksp={use_ksp}");
            assert_eq!(loaded.fingerprint(), expected_fp, "use_ksp={use_ksp}");

            // Reference RFC 10073 signature verifies against our reloaded identity.
            assert_eq!(loaded.identity().verify(&msg, &ref_sig), Ok(()));

            // Signature produced by the reloaded Windows hybrid verifies against
            // the RFC 10073 canonical identity AND against ring P-256 independently.
            let produced = loaded.signer.sign(&msg).unwrap();
            assert_eq!(expected_identity.verify(&msg, &produced), Ok(()));
            let m_prime = composite_message_representative(&msg);
            ring::signature::UnparsedPublicKey::new(
                &ring::signature::ECDSA_P256_SHA256_ASN1,
                p256_pk.as_uncompressed(),
            )
            .verify(&m_prime, &produced[ML_DSA_65_SIGNATURE_LEN..])
            .expect("RFC 10073 ECDSA half verifies independently");

            drop(loaded);
            drop(custody);
            assert_eq!(ncrypt.open_handles(), 0);
            assert_eq!(ncrypt.bad_frees(), 0);
        }
    }

    #[test]
    fn windows_standalone_software_87_prefers_ksp_and_falls_back_to_dpapi_on_unsupported() {
        use crate::serving::{
            identity_custody::{InstallMode, PrepareRequest},
            identity_policy::SoftwareFallbackTier,
            identity_selection::SelectedTarget,
        };

        // 1. Software KSP supports ML-DSA-87 -> WindowsSoftwareKsp.
        let dir1 = tempfile::tempdir().unwrap();
        let ncrypt1 = FakeNCrypt::leaked();
        let dpapi1 = FakeDpapi::leaked();
        let custody1 = test_windows_custody(dir1.path(), ncrypt1, dpapi1);
        let prepared1 = custody1
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(SoftwareFallbackTier::System),
                grants_consent: Some(SoftwareFallbackTier::System),
            })
            .unwrap();
        assert!(matches!(
            prepared1.marker().storage,
            StorageReference::WindowsSoftwareKsp { .. }
        ));
        let verified1 = custody1.verify(prepared1).unwrap();
        let installed1 = custody1.install(verified1, InstallMode::FirstUse).unwrap();
        let fp1 = installed1.loaded.fingerprint();
        drop(installed1);
        drop(custody1);

        let restarted1 = test_windows_custody(dir1.path(), ncrypt1, dpapi1);
        let loaded1 = restarted1.load().unwrap();
        assert_eq!(loaded1.fingerprint(), fp1);
        let sig1 = loaded1.signer.sign(b"ksp-87-after-restart").unwrap();
        assert_eq!(
            loaded1.identity().verify(b"ksp-87-after-restart", &sig1),
            Ok(())
        );
        assert_eq!(dpapi1.protect_calls(), 0);
        // Standalone ML-DSA-87 signs with empty context (no PQDSA padding flag needed).
        assert!(
            ncrypt1
                .pqdsa_signs()
                .iter()
                .all(|(ctx, flags)| ctx.is_empty() && (*flags & NCRYPT_SILENT_FLAG != 0))
        );
        drop(loaded1);
        drop(restarted1);
        assert_eq!(ncrypt1.open_handles(), 0);

        // 2. Software KSP lacks ML-DSA -> descends to WindowsDpapiSeed.
        let dir2 = tempfile::tempdir().unwrap();
        let ncrypt2 = FakeNCrypt::leaked();
        ncrypt2.set_ksp_ml_dsa_support(false);
        let dpapi2 = FakeDpapi::leaked();
        let custody2 = test_windows_custody(dir2.path(), ncrypt2, dpapi2);
        let prepared2 = custody2
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(SoftwareFallbackTier::System),
                grants_consent: Some(SoftwareFallbackTier::System),
            })
            .unwrap();
        assert!(matches!(
            prepared2.marker().storage,
            StorageReference::WindowsDpapiSeed { .. }
        ));
        let verified2 = custody2.verify(prepared2).unwrap();
        let installed2 = custody2.install(verified2, InstallMode::FirstUse).unwrap();
        let fp2 = installed2.loaded.fingerprint();
        drop(installed2);
        drop(custody2);

        let restarted2 = test_windows_custody(dir2.path(), ncrypt2, dpapi2);
        let loaded2 = restarted2.load().unwrap();
        assert_eq!(loaded2.fingerprint(), fp2);
        let sig2 = loaded2.signer.sign(b"dpapi-87-after-restart").unwrap();
        assert_eq!(
            loaded2.identity().verify(b"dpapi-87-after-restart", &sig2),
            Ok(())
        );
        drop(loaded2);
        drop(restarted2);
        assert_eq!(ncrypt2.open_handles(), 0);
    }

    #[test]
    fn windows_partial_create_failure_closes_handles_and_cleans_up_tpm_key() {
        // KSP failure after TPM key creation must close TPM handle and delete TPM key.
        let ncrypt = FakeNCrypt::leaked();
        ncrypt.fail_next_on(
            ProviderKind::SoftwareKsp,
            Call::FinalizeKey,
            ERROR_NO_SUCH_LOGON_SESSION,
        );
        let dpapi = FakeDpapi::leaked();
        let backend = WindowsIdentityBackend::new(ncrypt, dpapi, fast_signing());
        let err = backend
            .create(BackendCreateTarget::Hybrid, "label")
            .err()
            .unwrap();
        assert!(matches!(
            err,
            BackendError::Blocked {
                cause: CustodyBlockCause::NetworkLogon,
                ..
            }
        ));
        assert_eq!(ncrypt.total_kept(), 0, "TPM and KSP keys both cleaned up");
        assert_eq!(ncrypt.open_handles(), 0);
        assert_eq!(ncrypt.bad_frees(), 0);

        // DPAPI failure after TPM key creation (when KSP lacks ML-DSA) must also delete TPM key.
        let ncrypt2 = FakeNCrypt::leaked();
        ncrypt2.set_ksp_ml_dsa_support(false);
        let dpapi2 = FakeDpapi::leaked();
        dpapi2.fail_next_protect(WIN32_NTE_BAD_KEY_STATE);
        let backend2 = WindowsIdentityBackend::new(ncrypt2, dpapi2, fast_signing());
        let err2 = backend2
            .create(BackendCreateTarget::Hybrid, "label")
            .err()
            .unwrap();
        assert!(matches!(
            err2,
            BackendError::Blocked {
                cause: CustodyBlockCause::StoreLocked,
                ..
            }
        ));
        assert_eq!(ncrypt2.total_kept(), 0, "TPM key deleted when DPAPI failed");
        assert_eq!(ncrypt2.open_handles(), 0);
        assert_eq!(ncrypt2.bad_frees(), 0);
    }

    #[test]
    fn windows_open_rejects_wrong_key_pin_mismatch_wrong_algorithm_and_corrupt_dpapi() {
        use crate::serving::{
            identity_custody::{CustodyFailure, InstallMode, PrepareRequest, RecoveryDisposition},
            identity_selection::SelectedTarget,
        };

        // 1. Replace TPM P-256 key -> FingerprintMismatch on load.
        let dir1 = tempfile::tempdir().unwrap();
        let ncrypt1 = FakeNCrypt::leaked();
        let dpapi1 = FakeDpapi::leaked();
        let custody1 = test_windows_custody(dir1.path(), ncrypt1, dpapi1);
        let p1 = custody1
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let v1 = custody1.verify(p1).unwrap();
        let installed1 = custody1.install(v1, InstallMode::FirstUse).unwrap();
        drop(installed1);
        drop(custody1);

        ncrypt1.replace_keys();
        let restarted1 = test_windows_custody(dir1.path(), ncrypt1, dpapi1);
        let err1 = restarted1.load().err().unwrap();
        assert!(
            matches!(
                err1,
                CustodyFailure::Problem(ref p)
                    if p.disposition == RecoveryDisposition::ConfirmedPermanentLoss
                        && p.permanent_cause == Some(PermanentLossCause::FingerprintMismatch)
            ),
            "expected FingerprintMismatch, got {err1:?}"
        );

        // 2. Replace KSP ML-DSA-65 key with an ML-DSA-87 key -> AlgorithmMismatch.
        let dir2 = tempfile::tempdir().unwrap();
        let ncrypt2 = FakeNCrypt::leaked();
        let dpapi2 = FakeDpapi::leaked();
        let custody2 = test_windows_custody(dir2.path(), ncrypt2, dpapi2);
        let p2 = custody2
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let ksp_item2 = match p2.marker().storage {
            StorageReference::WindowsHybrid {
                ml_dsa_65: WindowsSoftwareRef::SoftwareKsp { item },
                ..
            } => item,
            _ => panic!("expected KSP hybrid"),
        };
        let v2 = custody2.verify(p2).unwrap();
        let installed2 = custody2.install(v2, InstallMode::FirstUse).unwrap();
        drop(installed2);
        drop(custody2);

        ncrypt2.insert_key(
            ProviderKind::SoftwareKsp,
            &key_name(&ksp_item2),
            FakeKeyMaterial::MlDsa87(*generate_ml_dsa_seed().unwrap()),
        );
        let restarted2 = test_windows_custody(dir2.path(), ncrypt2, dpapi2);
        let err2 = restarted2.load().err().unwrap();
        assert!(
            matches!(
                err2,
                CustodyFailure::Problem(ref p)
                    if p.disposition == RecoveryDisposition::ConfirmedPermanentLoss
                        && p.permanent_cause == Some(PermanentLossCause::AlgorithmMismatch)
            ),
            "expected AlgorithmMismatch, got {err2:?}"
        );

        // 3. Corrupt DPAPI blob in server-identity.json -> CorruptMaterial (guarded recovery).
        let dir3 = tempfile::tempdir().unwrap();
        let ncrypt3 = FakeNCrypt::leaked();
        ncrypt3.set_ksp_ml_dsa_support(false);
        let dpapi3 = FakeDpapi::leaked();
        let custody3 = test_windows_custody(dir3.path(), ncrypt3, dpapi3);
        let p3 = custody3
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let v3 = custody3.verify(p3).unwrap();
        let installed3 = custody3.install(v3, InstallMode::FirstUse).unwrap();
        let mut marker3 = installed3.loaded.marker.marker.clone();
        drop(installed3);
        drop(custody3);

        if let StorageReference::WindowsHybrid {
            ml_dsa_65: WindowsSoftwareRef::DpapiSeed { protected_seed },
            ..
        } = &mut marker3.storage
        {
            protected_seed[0] ^= 0xFF;
        }
        std::fs::write(
            dir3.path()
                .join(crate::serving::identity_custody::IDENTITY_MARKER_FILE),
            marker3.to_json_bytes().unwrap(),
        )
        .unwrap();

        let restarted3 = test_windows_custody(dir3.path(), ncrypt3, dpapi3);
        let err3 = restarted3.load().err().unwrap();
        assert!(
            matches!(
                err3,
                CustodyFailure::Problem(ref p)
                    if p.disposition == RecoveryDisposition::ConfirmedPermanentLoss
                        && p.permanent_cause == Some(PermanentLossCause::CorruptMaterial)
            ),
            "expected CorruptMaterial, got {err3:?}"
        );

        // 4. DPAPI unprotects wrong seed length (16 bytes instead of 32) -> CorruptMaterial.
        let dir4 = tempfile::tempdir().unwrap();
        let ncrypt4 = FakeNCrypt::leaked();
        ncrypt4.set_ksp_ml_dsa_support(false);
        let dpapi4 = FakeDpapi::leaked();
        let custody4 = test_windows_custody(dir4.path(), ncrypt4, dpapi4);
        let p4 = custody4
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let v4 = custody4.verify(p4).unwrap();
        let installed4 = custody4.install(v4, InstallMode::FirstUse).unwrap();
        drop(installed4);
        drop(custody4);

        dpapi4.override_next_unprotect(vec![0xAA; 16]);
        let restarted4 = test_windows_custody(dir4.path(), ncrypt4, dpapi4);
        let err4 = restarted4.load().err().unwrap();
        assert!(
            matches!(
                err4,
                CustodyFailure::Problem(ref p)
                    if p.disposition == RecoveryDisposition::ConfirmedPermanentLoss
                        && p.permanent_cause == Some(PermanentLossCause::CorruptMaterial)
            ),
            "expected CorruptMaterial on bad seed length, got {err4:?}"
        );
    }

    #[test]
    fn windows_open_blocks_without_permanent_loss_on_absent_tpm_locked_logon_and_os_downgrade() {
        use crate::serving::{
            identity_custody::{CustodyFailure, InstallMode, PrepareRequest, RecoveryDisposition},
            identity_selection::SelectedTarget,
        };

        let dir = tempfile::tempdir().unwrap();
        let ncrypt = FakeNCrypt::leaked();
        let dpapi = FakeDpapi::leaked();
        let custody = test_windows_custody(dir.path(), ncrypt, dpapi);
        let p = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let v = custody.verify(p).unwrap();
        let installed = custody.install(v, InstallMode::FirstUse).unwrap();
        let fp = installed.loaded.fingerprint();
        drop(installed);
        drop(custody);

        // 1. Temporarily absent TPM on reload -> RemediationOnly (NOT permanent loss).
        ncrypt.fail_next_on(
            ProviderKind::Platform,
            Call::OpenStorageProvider,
            NTE_DEVICE_NOT_READY,
        );
        let err = test_windows_custody(dir.path(), ncrypt, dpapi)
            .load()
            .err()
            .unwrap();
        assert!(matches!(
            err,
            CustodyFailure::Problem(ref p)
                if p.disposition == RecoveryDisposition::RemediationOnly
                    && p.block_cause == Some(CustodyBlockCause::TemporarilyMissingDevice)
        ));

        // 2. Network logon on reload -> RemediationOnly (NetworkLogon).
        ncrypt.fail_next_on(
            ProviderKind::Platform,
            Call::OpenKey,
            ERROR_NO_SUCH_LOGON_SESSION,
        );
        let err = test_windows_custody(dir.path(), ncrypt, dpapi)
            .load()
            .err()
            .unwrap();
        assert!(matches!(
            err,
            CustodyFailure::Problem(ref p)
                if p.disposition == RecoveryDisposition::RemediationOnly
                    && p.block_cause == Some(CustodyBlockCause::NetworkLogon)
        ));

        // 3. OS downgrade losing Software KSP ML-DSA support -> OsSupportLost (NOT permanent loss).
        ncrypt.set_ksp_ml_dsa_support(false);
        let err = test_windows_custody(dir.path(), ncrypt, dpapi)
            .load()
            .err()
            .unwrap();
        assert!(matches!(
            err,
            CustodyFailure::Problem(ref p)
                if p.disposition == RecoveryDisposition::RemediationOnly
                    && p.block_cause == Some(CustodyBlockCause::OsSupportLost)
        ));

        // 4. Restore KSP support -> identity still loads cleanly with the exact same fingerprint!
        ncrypt.set_ksp_ml_dsa_support(true);
        let loaded = test_windows_custody(dir.path(), ncrypt, dpapi)
            .load()
            .unwrap();
        assert_eq!(loaded.fingerprint(), fp);
        drop(loaded);
        assert_eq!(ncrypt.open_handles(), 0);

        // 5. Locked DPAPI on reopen of a DPAPI-backed hybrid -> FixableUnlock / RemediationOnly
        // (NEVER permanent loss!), and recovers cleanly once unlocked.
        let dir_dpapi = tempfile::tempdir().unwrap();
        let ncrypt_dpapi = FakeNCrypt::leaked();
        ncrypt_dpapi.set_ksp_ml_dsa_support(false);
        let dpapi_locked = FakeDpapi::leaked();
        let custody_dpapi = test_windows_custody(dir_dpapi.path(), ncrypt_dpapi, dpapi_locked);
        let pd = custody_dpapi
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let vd = custody_dpapi.verify(pd).unwrap();
        let installed_d = custody_dpapi.install(vd, InstallMode::FirstUse).unwrap();
        let fp_d = installed_d.loaded.fingerprint();
        drop(installed_d);
        drop(custody_dpapi);

        dpapi_locked.fail_next_unprotect(WIN32_NTE_BAD_KEY_STATE);
        let err_locked = test_windows_custody(dir_dpapi.path(), ncrypt_dpapi, dpapi_locked)
            .load()
            .err()
            .unwrap();
        assert!(matches!(
            err_locked,
            CustodyFailure::Problem(ref p)
                if p.disposition == RecoveryDisposition::FixableUnlock
                    && p.block_cause == Some(CustodyBlockCause::StoreLocked)
        ));

        dpapi_locked.fail_next_unprotect(WIN32_ERROR_NO_SUCH_LOGON_SESSION);
        let err_net = test_windows_custody(dir_dpapi.path(), ncrypt_dpapi, dpapi_locked)
            .load()
            .err()
            .unwrap();
        assert!(matches!(
            err_net,
            CustodyFailure::Problem(ref p)
                if p.disposition == RecoveryDisposition::RemediationOnly
                    && p.block_cause == Some(CustodyBlockCause::NetworkLogon)
        ));

        let loaded_d = test_windows_custody(dir_dpapi.path(), ncrypt_dpapi, dpapi_locked)
            .load()
            .unwrap();
        assert_eq!(loaded_d.fingerprint(), fp_d);
        drop(loaded_d);
        assert_eq!(ncrypt_dpapi.open_handles(), 0);
    }

    #[test]
    fn windows_hybrid_signing_reopens_stale_handles_once_and_invalidates_on_wrong_key_or_clear() {
        use crate::serving::{
            identity_custody::{
                IdentityRecordState, InstallMode, PrepareRequest, RecoveryDisposition,
            },
            identity_selection::SelectedTarget,
        };

        let dir = tempfile::tempdir().unwrap();
        let ncrypt = FakeNCrypt::leaked();
        let dpapi = FakeDpapi::leaked();
        let custody = test_windows_custody(dir.path(), ncrypt, dpapi);
        let p = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let v = custody.verify(p).unwrap();
        let installed = custody.install(v, InstallMode::FirstUse).unwrap();
        let loaded = installed.loaded;

        // 1. Stale handles on both PCP and KSP (sleep/resume) reopen once and sign cleanly.
        ncrypt.invalidate_handles();
        let sig = loaded.signer.sign(b"after-sleep").unwrap();
        assert_eq!(loaded.identity().verify(b"after-sleep", &sig), Ok(()));

        // 2. Stale KSP handle alone reopens and signs cleanly.
        ncrypt.invalidate_provider_handles(ProviderKind::SoftwareKsp);
        let sig2 = loaded.signer.sign(b"after-ksp-handle-loss").unwrap();
        assert_eq!(
            loaded.identity().verify(b"after-ksp-handle-loss", &sig2),
            Ok(())
        );

        // 3. Busy TPM retries transparently within the single hybrid job.
        ncrypt.fail_next_on(ProviderKind::Platform, Call::SignHash, TPM_20_E_RETRY);
        let sig3 = loaded.signer.sign(b"after-busy-tpm").unwrap();
        assert_eq!(loaded.identity().verify(b"after-busy-tpm", &sig3), Ok(()));

        // 4. Wrong key swapped in before handle reopen -> permanent invalidation of entire identity!
        ncrypt.replace_keys();
        ncrypt.invalidate_provider_handles(ProviderKind::Platform);
        let err = loaded.signer.sign(b"must-invalidate").unwrap_err();
        assert!(
            matches!(err, shaman_identity::SignError::Permanent(_)),
            "expected permanent error on wrong key during reopen, got {err:?}"
        );
        let status = custody.status().unwrap();
        assert!(matches!(
            status.record,
            IdentityRecordState::Unusable { ref problem, .. }
                if problem.disposition == RecoveryDisposition::ConfirmedPermanentLoss
        ));
        assert!(status.runtime_invalidation.is_some());
        // Subsequent signatures are refused immediately without touching CNG.
        let calls_before = ncrypt.total_calls();
        assert!(matches!(
            loaded.signer.sign(b"stays-invalidated"),
            Err(shaman_identity::SignError::Permanent(_))
        ));
        assert_eq!(ncrypt.total_calls(), calls_before);

        drop(loaded);
        drop(custody);
        assert_eq!(ncrypt.open_handles(), 0);

        // 5. Virtual cleared TPM (`TPM_20_E_INTEGRITY`) or erased KSP key during signing
        // permanently invalidates the entire loaded hybrid identity.
        let dir2 = tempfile::tempdir().unwrap();
        let ncrypt2 = FakeNCrypt::leaked();
        let dpapi2 = FakeDpapi::leaked();
        let custody2 = test_windows_custody(dir2.path(), ncrypt2, dpapi2);
        let p2 = custody2
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let v2 = custody2.verify(p2).unwrap();
        let loaded2 = custody2.install(v2, InstallMode::FirstUse).unwrap().loaded;

        ncrypt2.clear_provider(ProviderKind::Platform);
        ncrypt2.fail_next_on(ProviderKind::Platform, Call::SignHash, TPM_20_E_INTEGRITY);
        assert!(matches!(
            loaded2.signer.sign(b"cleared-tpm"),
            Err(shaman_identity::SignError::Permanent(_))
        ));
        assert!(custody2.status().unwrap().runtime_invalidation.is_some());

        drop(loaded2);
        drop(custody2);
        assert_eq!(ncrypt2.open_handles(), 0);
    }

    #[test]
    fn windows_delete_external_cleans_up_both_pcp_and_ksp_and_rejects_foreign_markers() {
        let ncrypt = FakeNCrypt::leaked();
        let dpapi = FakeDpapi::leaked();
        let backend = WindowsIdentityBackend::new(ncrypt, dpapi, fast_signing());

        let created = backend
            .create(BackendCreateTarget::Hybrid, "delete-test")
            .unwrap();
        let storage = created.storage.clone();
        drop(created.signer);
        assert_eq!(ncrypt.kept_in(ProviderKind::Platform).len(), 1);
        assert_eq!(ncrypt.kept_in(ProviderKind::SoftwareKsp).len(), 1);

        // Even if PCP delete fails (e.g. cleared TPM returns TPM_20_E_INTEGRITY on open),
        // KSP key is STILL deleted rather than leaked.
        ncrypt.fail_next_on(ProviderKind::Platform, Call::OpenKey, TPM_20_E_INTEGRITY);
        let err = backend.delete_external(&storage).unwrap_err();
        assert!(matches!(
            err,
            BackendError::Permanent {
                cause: PermanentLossCause::HardwareRefusal,
                ..
            }
        ));
        assert_eq!(
            ncrypt.kept_in(ProviderKind::SoftwareKsp).len(),
            0,
            "KSP key deleted even when PCP delete failed"
        );

        // Retrying delete now cleans up the remaining PCP key (and ignores already-gone KSP key).
        backend.delete_external(&storage).unwrap();
        assert_eq!(ncrypt.total_kept(), 0);
        assert_eq!(ncrypt.open_handles(), 0);

        // Foreign platform storage references fail closed as PlatformMismatch.
        let foreign = StorageReference::LinuxSecretService {
            item: ItemId::random(),
        };
        assert!(matches!(
            backend.open(IdentityKind::SoftwareMlDsa87, &foreign),
            Err(BackendError::Permanent {
                cause: PermanentLossCause::PlatformMismatch,
                ..
            })
        ));
        assert!(matches!(
            backend.delete_external(&foreign),
            Err(BackendError::Permanent {
                cause: PermanentLossCause::PlatformMismatch,
                ..
            })
        ));
    }

    #[test]
    fn windows_ksp_sign_unsupported_descends_cleanly_to_dpapi_for_probe_and_create() {
        use crate::serving::{
            identity_custody::{InstallMode, PrepareRequest, ProbeCancellation, ProbeOutcome},
            identity_policy::SoftwareFallbackTier,
            identity_selection::{
                IdentityBuildKind, IdentityControls, InteractionMode, SelectedTarget,
            },
        };

        // Test both confirmed-unsupported statuses (`NTE_NOT_SUPPORTED` and `NTE_BAD_ALGID`)
        // when Software KSP supports algorithm probing, key creation, and export, but rejects
        // `NCryptSignHash`. Both probe and create must delete any unused KSP key and descend
        // cleanly to DPAPI for hybrid ML-DSA-65 and standalone ML-DSA-87.
        for unsupported in [NTE_NOT_SUPPORTED, NTE_BAD_ALGID] {
            // 1. Hybrid ML-DSA-65: probe + create + verify + install + restart + sign.
            let dir_h = tempfile::tempdir().unwrap();
            let ncrypt_h = FakeNCrypt::leaked();
            let dpapi_h = FakeDpapi::leaked();
            let custody_h = test_windows_custody(dir_h.path(), ncrypt_h, dpapi_h);

            // Fail SignPqdsa during both hybrid probe and software-system probe.
            ncrypt_h.fail_next_on(ProviderKind::SoftwareKsp, Call::SignPqdsa, unsupported);
            ncrypt_h.fail_next_on(ProviderKind::SoftwareKsp, Call::SignPqdsa, unsupported);
            let controls = IdentityControls {
                build: IdentityBuildKind::Release,
                strategy: None,
                software_store: None,
                interaction: InteractionMode::Interactive,
            };
            let ProbeOutcome::Completed(report) =
                custody_h.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
            else {
                panic!("expected completed probe");
            };
            assert_eq!(
                report.capabilities.hybrid,
                Some(CapabilityProbeResult::Available {
                    storage_label: WINDOWS_HYBRID_DPAPI_LABEL.to_owned(),
                }),
                "hybrid probe descends to DPAPI on {unsupported}"
            );
            assert_eq!(
                report.capabilities.software_system,
                Some(CapabilityProbeResult::Available {
                    storage_label: WINDOWS_DPAPI_LABEL.to_owned(),
                }),
                "software-system probe descends to DPAPI on {unsupported}"
            );
            assert_eq!(ncrypt_h.total_kept(), 0);
            assert_eq!(ncrypt_h.open_handles(), 0);

            // Fail SignPqdsa during create_hybrid -> unused KSP key deleted, DPAPI chosen.
            ncrypt_h.fail_next_on(ProviderKind::SoftwareKsp, Call::SignPqdsa, unsupported);
            let prepared_h = custody_h
                .prepare(PrepareRequest {
                    target: SelectedTarget::Hybrid,
                    grants_consent: None,
                })
                .unwrap();
            assert!(matches!(
                prepared_h.marker().storage,
                StorageReference::WindowsHybrid {
                    ml_dsa_65: WindowsSoftwareRef::DpapiSeed { .. },
                    ..
                }
            ));
            assert_eq!(
                ncrypt_h.kept_in(ProviderKind::SoftwareKsp).len(),
                0,
                "unused KSP ML-DSA-65 key must be deleted when descending to DPAPI"
            );
            assert_eq!(ncrypt_h.kept_in(ProviderKind::Platform).len(), 1);
            let verified_h = custody_h.verify(prepared_h).unwrap();
            let installed_h = custody_h
                .install(verified_h, InstallMode::FirstUse)
                .unwrap();
            let fp_h = installed_h.loaded.fingerprint();
            drop(installed_h);
            drop(custody_h);

            let restarted_h = test_windows_custody(dir_h.path(), ncrypt_h, dpapi_h);
            let reloaded_h = restarted_h.load().unwrap();
            assert_eq!(reloaded_h.fingerprint(), fp_h);
            let sig_h = reloaded_h
                .signer
                .sign(b"hybrid-after-ksp-sign-fallback")
                .unwrap();
            assert_eq!(
                reloaded_h
                    .identity()
                    .verify(b"hybrid-after-ksp-sign-fallback", &sig_h),
                Ok(())
            );
            drop(reloaded_h);
            drop(restarted_h);
            assert_eq!(ncrypt_h.open_handles(), 0);

            // 2. Standalone Software ML-DSA-87: create + verify + install + restart + sign.
            let dir_s = tempfile::tempdir().unwrap();
            let ncrypt_s = FakeNCrypt::leaked();
            let dpapi_s = FakeDpapi::leaked();
            let custody_s = test_windows_custody(dir_s.path(), ncrypt_s, dpapi_s);
            ncrypt_s.fail_next_on(ProviderKind::SoftwareKsp, Call::SignPqdsa, unsupported);
            let prepared_s = custody_s
                .prepare(PrepareRequest {
                    target: SelectedTarget::Software(SoftwareFallbackTier::System),
                    grants_consent: Some(SoftwareFallbackTier::System),
                })
                .unwrap();
            assert!(matches!(
                prepared_s.marker().storage,
                StorageReference::WindowsDpapiSeed { .. }
            ));
            assert_eq!(
                ncrypt_s.kept_in(ProviderKind::SoftwareKsp).len(),
                0,
                "unused KSP ML-DSA-87 key must be deleted when descending to DPAPI"
            );
            let verified_s = custody_s.verify(prepared_s).unwrap();
            let installed_s = custody_s
                .install(verified_s, InstallMode::FirstUse)
                .unwrap();
            let fp_s = installed_s.loaded.fingerprint();
            drop(installed_s);
            drop(custody_s);

            let restarted_s = test_windows_custody(dir_s.path(), ncrypt_s, dpapi_s);
            let reloaded_s = restarted_s.load().unwrap();
            assert_eq!(reloaded_s.fingerprint(), fp_s);
            let sig_s = reloaded_s
                .signer
                .sign(b"sw87-after-ksp-sign-fallback")
                .unwrap();
            assert_eq!(
                reloaded_s
                    .identity()
                    .verify(b"sw87-after-ksp-sign-fallback", &sig_s),
                Ok(())
            );
            drop(reloaded_s);
            drop(restarted_s);
            assert_eq!(ncrypt_s.open_handles(), 0);
        }
    }

    #[test]
    fn windows_open_separates_hybrid_tpm_loss_ksp_loss_and_ksp_key_swap() {
        use crate::serving::{
            identity_custody::{CustodyFailure, InstallMode, PrepareRequest, RecoveryDisposition},
            identity_selection::SelectedTarget,
        };

        let make_installed_hybrid = |dir: &std::path::Path| {
            let ncrypt = FakeNCrypt::leaked();
            let dpapi = FakeDpapi::leaked();
            let custody = test_windows_custody(dir, ncrypt, dpapi);
            let p = custody
                .prepare(PrepareRequest {
                    target: SelectedTarget::Hybrid,
                    grants_consent: None,
                })
                .unwrap();
            let ksp_item = match p.marker().storage {
                StorageReference::WindowsHybrid {
                    ml_dsa_65: WindowsSoftwareRef::SoftwareKsp { item },
                    ..
                } => item,
                _ => panic!("expected SoftwareKsp hybrid"),
            };
            let v = custody.verify(p).unwrap();
            let installed = custody.install(v, InstallMode::FirstUse).unwrap();
            drop(installed);
            drop(custody);
            (ncrypt, dpapi, ksp_item)
        };

        // 1. Lose TPM P-256 alone (KSP ML-DSA-65 stays intact) -> KeyErased.
        let dir1 = tempfile::tempdir().unwrap();
        let (ncrypt1, dpapi1, _) = make_installed_hybrid(dir1.path());
        ncrypt1.clear_provider(ProviderKind::Platform);
        assert_eq!(ncrypt1.kept_in(ProviderKind::SoftwareKsp).len(), 1);
        let err1 = test_windows_custody(dir1.path(), ncrypt1, dpapi1)
            .load()
            .err()
            .unwrap();
        assert!(
            matches!(
                err1,
                CustodyFailure::Problem(ref p)
                    if p.disposition == RecoveryDisposition::ConfirmedPermanentLoss
                        && p.permanent_cause == Some(PermanentLossCause::KeyErased)
            ),
            "expected KeyErased for missing TPM P-256 alone, got {err1:?}"
        );

        // 2. TPM P-256 refuses with TPM_20_E_INTEGRITY (KSP ML-DSA-65 stays intact) -> HardwareRefusal.
        let dir2 = tempfile::tempdir().unwrap();
        let (ncrypt2, dpapi2, _) = make_installed_hybrid(dir2.path());
        ncrypt2.fail_next_on(ProviderKind::Platform, Call::OpenKey, TPM_20_E_INTEGRITY);
        let err2 = test_windows_custody(dir2.path(), ncrypt2, dpapi2)
            .load()
            .err()
            .unwrap();
        assert!(
            matches!(
                err2,
                CustodyFailure::Problem(ref p)
                    if p.disposition == RecoveryDisposition::ConfirmedPermanentLoss
                        && p.permanent_cause == Some(PermanentLossCause::HardwareRefusal)
            ),
            "expected HardwareRefusal for TPM integrity refusal alone, got {err2:?}"
        );

        // 3. Lose Software KSP ML-DSA-65 alone (TPM P-256 stays intact) -> KeyErased.
        let dir3 = tempfile::tempdir().unwrap();
        let (ncrypt3, dpapi3, _) = make_installed_hybrid(dir3.path());
        ncrypt3.clear_provider(ProviderKind::SoftwareKsp);
        assert_eq!(ncrypt3.kept_in(ProviderKind::Platform).len(), 1);
        let err3 = test_windows_custody(dir3.path(), ncrypt3, dpapi3)
            .load()
            .err()
            .unwrap();
        assert!(
            matches!(
                err3,
                CustodyFailure::Problem(ref p)
                    if p.disposition == RecoveryDisposition::ConfirmedPermanentLoss
                        && p.permanent_cause == Some(PermanentLossCause::KeyErased)
            ),
            "expected KeyErased for missing KSP ML-DSA-65 alone, got {err3:?}"
        );
        assert_eq!(ncrypt3.open_handles(), 0);

        // 4. Swap in a different ML-DSA-65 key in Software KSP (TPM P-256 stays intact) -> FingerprintMismatch.
        let dir4 = tempfile::tempdir().unwrap();
        let (ncrypt4, dpapi4, ksp_item4) = make_installed_hybrid(dir4.path());
        ncrypt4.insert_key(
            ProviderKind::SoftwareKsp,
            &key_name(&ksp_item4),
            FakeKeyMaterial::MlDsa65(*generate_ml_dsa_seed().unwrap()),
        );
        let err4 = test_windows_custody(dir4.path(), ncrypt4, dpapi4)
            .load()
            .err()
            .unwrap();
        assert!(
            matches!(
                err4,
                CustodyFailure::Problem(ref p)
                    if p.disposition == RecoveryDisposition::ConfirmedPermanentLoss
                        && p.permanent_cause == Some(PermanentLossCause::FingerprintMismatch)
            ),
            "expected FingerprintMismatch for swapped KSP ML-DSA-65 key, got {err4:?}"
        );
        assert_eq!(ncrypt4.open_handles(), 0);
    }

    #[test]
    fn windows_signing_invalidates_on_ksp_hybrid_loss_or_swap_and_reopens_standalone_ksp_87() {
        use super::super::assert_lowercase_domain_terms;
        use crate::serving::{
            identity_custody::{
                IdentityRecordState, InstallMode, PrepareRequest, RecoveryDisposition,
            },
            identity_policy::SoftwareFallbackTier,
            identity_selection::SelectedTarget,
        };

        // 1. Hybrid signing: losing Software KSP ML-DSA-65 half (`NTE_BAD_KEYSET` during sign)
        // immediately invalidates the entire loaded hybrid identity.
        let dir1 = tempfile::tempdir().unwrap();
        let ncrypt1 = FakeNCrypt::leaked();
        let dpapi1 = FakeDpapi::leaked();
        let custody1 = test_windows_custody(dir1.path(), ncrypt1, dpapi1);
        let p1 = custody1
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let v1 = custody1.verify(p1).unwrap();
        let loaded1 = custody1.install(v1, InstallMode::FirstUse).unwrap().loaded;

        ncrypt1.clear_provider(ProviderKind::SoftwareKsp);
        ncrypt1.fail_next_on(ProviderKind::SoftwareKsp, Call::SignPqdsa, NTE_BAD_KEYSET);
        let err1 = loaded1.signer.sign(b"ksp-half-lost").unwrap_err();
        assert!(
            matches!(err1, shaman_identity::SignError::Permanent(_)),
            "expected permanent error on KSP loss during signing, got {err1:?}"
        );
        let status1 = custody1.status().unwrap();
        assert!(matches!(
            status1.record,
            IdentityRecordState::Unusable { ref problem, .. }
                if problem.disposition == RecoveryDisposition::ConfirmedPermanentLoss
        ));
        assert!(status1.runtime_invalidation.is_some());
        let calls_before = ncrypt1.total_calls();
        assert!(matches!(
            loaded1.signer.sign(b"refused-after-ksp-loss"),
            Err(shaman_identity::SignError::Permanent(_))
        ));
        assert_eq!(ncrypt1.total_calls(), calls_before);
        drop(loaded1);
        drop(custody1);
        assert_eq!(ncrypt1.open_handles(), 0);

        // 2. Hybrid signing: swapping the Software KSP ML-DSA-65 key before stale-handle reopen
        // fails permanently with accurate Windows Software KSP wording (not "hardware") and
        // invalidates the entire loaded hybrid identity.
        let dir2 = tempfile::tempdir().unwrap();
        let ncrypt2 = FakeNCrypt::leaked();
        let dpapi2 = FakeDpapi::leaked();
        let custody2 = test_windows_custody(dir2.path(), ncrypt2, dpapi2);
        let p2 = custody2
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let ksp_item2 = match p2.marker().storage {
            StorageReference::WindowsHybrid {
                ml_dsa_65: WindowsSoftwareRef::SoftwareKsp { item },
                ..
            } => item,
            _ => panic!("expected SoftwareKsp hybrid"),
        };
        let v2 = custody2.verify(p2).unwrap();
        let loaded2 = custody2.install(v2, InstallMode::FirstUse).unwrap().loaded;

        ncrypt2.insert_key(
            ProviderKind::SoftwareKsp,
            &key_name(&ksp_item2),
            FakeKeyMaterial::MlDsa65(*generate_ml_dsa_seed().unwrap()),
        );
        ncrypt2.invalidate_provider_handles(ProviderKind::SoftwareKsp);
        let err2 = loaded2.signer.sign(b"ksp-half-swapped").unwrap_err();
        let shaman_identity::SignError::Permanent(msg2) = err2 else {
            panic!("expected permanent error on swapped KSP ML-DSA-65 key, got {err2:?}");
        };
        assert!(
            msg2.contains("Windows Software Key Storage Provider"),
            "copy should name Windows Software KSP: {msg2}"
        );
        assert!(
            !msg2.contains("hardware"),
            "Software KSP mismatch must not blame hardware: {msg2}"
        );
        assert_lowercase_domain_terms(&msg2);
        assert!(custody2.status().unwrap().runtime_invalidation.is_some());
        drop(loaded2);
        drop(custody2);
        assert_eq!(ncrypt2.open_handles(), 0);

        // 3. Standalone Software KSP ML-DSA-87 (`WindowsKspMlDsa87Job`): stale handle reopens
        // cleanly once, and a swapped ML-DSA-87 key on reopen permanently invalidates with
        // accurate Windows Software KSP wording.
        let dir3 = tempfile::tempdir().unwrap();
        let ncrypt3 = FakeNCrypt::leaked();
        let dpapi3 = FakeDpapi::leaked();
        let custody3 = test_windows_custody(dir3.path(), ncrypt3, dpapi3);
        let p3 = custody3
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(SoftwareFallbackTier::System),
                grants_consent: Some(SoftwareFallbackTier::System),
            })
            .unwrap();
        let ksp_item3 = match p3.marker().storage {
            StorageReference::WindowsSoftwareKsp { item } => item,
            _ => panic!("expected WindowsSoftwareKsp"),
        };
        let v3 = custody3.verify(p3).unwrap();
        let loaded3 = custody3.install(v3, InstallMode::FirstUse).unwrap().loaded;

        ncrypt3.invalidate_provider_handles(ProviderKind::SoftwareKsp);
        let sig3 = loaded3.signer.sign(b"standalone-ksp-reopened").unwrap();
        assert_eq!(
            loaded3.identity().verify(b"standalone-ksp-reopened", &sig3),
            Ok(())
        );

        ncrypt3.insert_key(
            ProviderKind::SoftwareKsp,
            &key_name(&ksp_item3),
            FakeKeyMaterial::MlDsa87(*generate_ml_dsa_seed().unwrap()),
        );
        ncrypt3.invalidate_provider_handles(ProviderKind::SoftwareKsp);
        let err3 = loaded3.signer.sign(b"standalone-ksp-swapped").unwrap_err();
        let shaman_identity::SignError::Permanent(msg3) = err3 else {
            panic!(
                "expected permanent error on swapped standalone KSP ML-DSA-87 key, got {err3:?}"
            );
        };
        assert!(
            msg3.contains("Windows Software Key Storage Provider"),
            "copy should name Windows Software KSP: {msg3}"
        );
        assert!(
            !msg3.contains("hardware"),
            "Software KSP mismatch must not blame hardware: {msg3}"
        );
        assert_lowercase_domain_terms(&msg3);
        let status3 = custody3.status().unwrap();
        assert!(matches!(
            status3.record,
            IdentityRecordState::Unusable { ref problem, .. }
                if problem.disposition == RecoveryDisposition::ConfirmedPermanentLoss
        ));
        assert!(status3.runtime_invalidation.is_some());
        drop(loaded3);
        drop(custody3);
        assert_eq!(ncrypt3.open_handles(), 0);
        assert_eq!(ncrypt3.bad_frees(), 0);
    }

    /// What runs on this PC's own CNG and DPAPI. CI runs the probe, DPAPI, and
    /// Software KSP tests on every Windows runner (which has no TPM).
    #[cfg(windows)]
    mod on_this_pc {
        use std::sync::Arc;

        use super::*;

        static NCRYPT: WindowsNCrypt = WindowsNCrypt;
        static DPAPI: WindowsDpapi = WindowsDpapi;

        /// The NUL-terminated wide string `text` points to, NUL and all.
        ///
        /// # Safety
        ///
        /// `text` points to a NUL-terminated string that lives for ever.
        unsafe fn wide_at(text: *const u16) -> &'static [u16] {
            let mut length = 0;
            // SAFETY: the string is read no further than its NUL.
            while unsafe { *text.add(length) } != 0 {
                length += 1;
            }
            // SAFETY: the string is `length` units and its NUL, and lives
            // for ever.
            unsafe { std::slice::from_raw_parts(text, length + 1) }
        }

        /// The provider, algorithm and blob type the store asks CNG for are
        /// the ones Windows names.
        #[test]
        fn the_names_cng_is_asked_for_are_windowss_own() {
            use windows_sys::Win32::Security::Cryptography as C;
            for (ours, theirs) in [
                (PLATFORM_PROVIDER, C::MS_PLATFORM_CRYPTO_PROVIDER),
                (SOFTWARE_KSP_PROVIDER, C::MS_KEY_STORAGE_PROVIDER),
                (ECDSA_P256, C::BCRYPT_ECDSA_P256_ALGORITHM),
                (ECC_PUBLIC_BLOB, C::BCRYPT_ECCPUBLIC_BLOB),
                (EXPORT_POLICY_PROPERTY, C::NCRYPT_EXPORT_POLICY_PROPERTY),
            ] {
                // SAFETY: each is a static NUL-terminated string.
                assert_eq!(Wide::new(ours).0, unsafe { wide_at(theirs) });
            }
        }

        /// Real Windows DPAPI (`CryptProtectData` / `CryptUnprotectData` with
        /// `CRYPTPROTECT_UI_FORBIDDEN`): verifies round-trip, cross-algorithm
        /// entropy separation, tamper rejection, and full DPAPI ML-DSA-87
        /// custody restart. Runs unelevated on every Windows runner.
        #[test]
        fn windows_dpapi_round_trips_rejects_corruption_and_reloads_ml_dsa_87() {
            let seed = generate_ml_dsa_seed().unwrap();
            let protected = DPAPI
                .protect(
                    seed.as_slice(),
                    DPAPI_ENTROPY_ML_DSA_87,
                    &Wide::new(DPAPI_DESCR_ML_DSA_87),
                )
                .expect("DPAPI protect succeeds unelevated");
            assert!(
                !protected.windows(seed.len()).any(|w| w == seed.as_slice()),
                "DPAPI output must not contain plaintext seed"
            );

            let unprotected = DPAPI
                .unprotect(&protected, DPAPI_ENTROPY_ML_DSA_87)
                .expect("DPAPI unprotect succeeds");
            assert_eq!(unprotected.as_slice(), seed.as_slice());

            // Wrong domain entropy (65 vs 87) is rejected as corrupt/bad data.
            let wrong_entropy = DPAPI
                .unprotect(&protected, DPAPI_ENTROPY_ML_DSA_65)
                .expect_err("wrong DPAPI entropy must fail");
            assert!(
                matches!(
                    dpapi_backend_error(wrong_entropy, DpapiDoing::UnprotectExisting),
                    BackendError::Permanent {
                        cause: PermanentLossCause::CorruptMaterial,
                        ..
                    }
                ),
                "unexpected error for wrong entropy: {wrong_entropy}"
            );

            // Bit-flipped DPAPI blob is rejected as CorruptMaterial.
            let mut tampered = protected.clone();
            let mid = tampered.len() / 2;
            tampered[mid] ^= 0xFF;
            let tampered_err = DPAPI
                .unprotect(&tampered, DPAPI_ENTROPY_ML_DSA_87)
                .expect_err("tampered DPAPI blob must fail");
            assert!(
                matches!(
                    dpapi_backend_error(tampered_err, DpapiDoing::UnprotectExisting),
                    BackendError::Permanent {
                        cause: PermanentLossCause::CorruptMaterial,
                        ..
                    }
                ),
                "unexpected error for tampered blob: {tampered_err}"
            );

            // End-to-end DPAPI ML-DSA-87 signer open/sign/verify round-trip.
            let backend = WindowsIdentityBackend::new(&NCRYPT, &DPAPI, HardwareSigning::default());
            let signer = backend
                .open(
                    IdentityKind::SoftwareMlDsa87,
                    &StorageReference::WindowsDpapiSeed {
                        protected_seed: protected,
                    },
                )
                .expect("open real DPAPI ML-DSA-87");
            let sig = signer.sign(b"windows-real-dpapi-check").unwrap();
            assert_eq!(
                signer.identity().verify(b"windows-real-dpapi-check", &sig),
                Ok(())
            );
        }

        /// RAII guard that deletes a throwaway Software KSP key on drop.
        struct ThrowawayKspKey {
            name: String,
        }

        impl Drop for ThrowawayKspKey {
            fn drop(&mut self) {
                if let Err(err) = delete_ksp_named(&NCRYPT, &self.name) {
                    eprintln!("throwaway Software KSP key {} left: {err}", self.name);
                }
            }
        }

        /// Exercises real Windows `Microsoft Software Key Storage Provider`
        /// ML-DSA-87 and ML-DSA-65 (with RFC 10073 `COMPOSITE_LABEL` context)
        /// where the running Windows build supports ML-DSA; skips cleanly ONLY
        /// on confirmed `NTE_NOT_SUPPORTED` / `NTE_BAD_ALGID`.
        #[test]
        fn windows_software_ksp_mldsa_create_non_exportable_sign_reopen_and_delete() {
            let provider = ProviderHandle::open_software_ksp(&NCRYPT)
                .expect("open Microsoft Software Key Storage Provider");
            match provider.supports_ml_dsa() {
                Ok(()) => {}
                Err(status) if is_ksp_ml_dsa_unsupported(status, KspDoing::ProbeMlDsa) => {
                    eprintln!(
                        "Windows Software KSP confirmed no ML-DSA support on this OS ({status}); \
                         skipping native KSP ML-DSA check"
                    );
                    return;
                }
                Err(status) => panic!("unexpected Software KSP ML-DSA probe error: {status}"),
            }
            drop(provider);

            // 1. Standalone ML-DSA-87 persisted key: create, verify non-exportable,
            // sign, verify, reopen, sign again, delete, confirm NTE_BAD_KEYSET.
            let item87 = ItemId::random();
            let name87 = key_name(&item87);
            let _guard87 = ThrowawayKspKey {
                name: name87.clone(),
            };
            let (opened87, pk87_vec) =
                match try_create_ksp_mldsa(&NCRYPT, &name87, MlDsaParamSet::MlDsa87)
                    .expect("create real Software KSP ML-DSA-87")
                {
                    KspCreateOutcome::Created { opened, public_key } => (opened, public_key),
                    KspCreateOutcome::ConfirmedUnsupported => {
                        eprintln!("Software KSP confirmed no ML-DSA-87 support; skipping");
                        return;
                    }
                };
            // Verify non-exportable: exporting private seed/key MUST be refused.
            for private_blob in ["PQDSAPRIVATESEEDBLOB", "PQDSAPRIVATEBLOB"] {
                assert!(
                    NCRYPT
                        .export_key(
                            opened87.key.0.raw,
                            &Wide::new(private_blob),
                            None,
                            NCRYPT_SILENT_FLAG,
                        )
                        .is_err(),
                    "non-exportable Software KSP key must refuse exporting {private_blob}"
                );
            }
            let pk87: [u8; ML_DSA_87_PUBLIC_KEY_LEN] = pk87_vec.try_into().unwrap();
            let id87 = CanonicalIdentity::software_ml_dsa_87(&pk87);
            let sig87 = opened87
                .key
                .sign_mldsa(b"real-ksp-87", b"", MlDsaParamSet::MlDsa87)
                .expect("sign with real Software KSP ML-DSA-87");
            assert_eq!(id87.verify(b"real-ksp-87", &sig87), Ok(()));
            drop(opened87);

            // Reopen after closing handle and verify again.
            let (reopened87, reopened_pk87) =
                open_ksp_mldsa(&NCRYPT, &name87, MlDsaParamSet::MlDsa87)
                    .expect("reopen real Software KSP ML-DSA-87");
            assert_eq!(reopened_pk87.as_slice(), pk87.as_slice());
            let sig87_again = reopened87
                .key
                .sign_mldsa(b"real-ksp-87-reopened", b"", MlDsaParamSet::MlDsa87)
                .expect("sign after reopen");
            assert_eq!(id87.verify(b"real-ksp-87-reopened", &sig87_again), Ok(()));
            drop(reopened87);

            delete_ksp_named(&NCRYPT, &name87).expect("delete throwaway KSP ML-DSA-87");
            assert!(matches!(
                open_ksp_mldsa(&NCRYPT, &name87, MlDsaParamSet::MlDsa87),
                Err(BackendError::Permanent {
                    cause: PermanentLossCause::KeyErased,
                    ..
                })
            ));

            // 2. Hybrid-half ML-DSA-65 with RFC 10073 COMPOSITE_LABEL context.
            let item65 = ItemId::random();
            let name65 = key_name(&item65);
            let _guard65 = ThrowawayKspKey {
                name: name65.clone(),
            };
            let (opened65, pk65_vec) =
                match try_create_ksp_mldsa(&NCRYPT, &name65, MlDsaParamSet::MlDsa65)
                    .expect("create real Software KSP ML-DSA-65")
                {
                    KspCreateOutcome::Created { opened, public_key } => (opened, public_key),
                    KspCreateOutcome::ConfirmedUnsupported => {
                        eprintln!("Software KSP confirmed no ML-DSA-65 support; skipping");
                        return;
                    }
                };
            let pk65: [u8; ML_DSA_65_PUBLIC_KEY_LEN] = pk65_vec.try_into().unwrap();
            let m_prime = composite_message_representative(b"real-ksp-65-composite");
            let sig65 = opened65
                .key
                .sign_mldsa(&m_prime, COMPOSITE_LABEL, MlDsaParamSet::MlDsa65)
                .expect("sign ML-DSA-65 with RFC 10073 composite context");
            // Pair with a scratch P-256 signature to verify both halves through CanonicalIdentity.
            let scratch_scalar = fake_p256::generate_scalar();
            let (qx, qy) = fake_p256::public_xy(&scratch_scalar);
            let scratch_p256 = P256PublicKey::from_spki_der(&p256_spki_from_xy(&qx, &qy)).unwrap();
            let digest = ring::digest::digest(&ring::digest::SHA256, &m_prime);
            let (r, s) =
                fake_p256::sign_digest(&scratch_scalar, digest.as_ref().try_into().unwrap());
            let ecdsa_der = ecdsa_der_from_rs(&r, &s).unwrap();
            let hybrid_id = CanonicalIdentity::hybrid(&pk65, scratch_p256);
            let mut combined = Vec::with_capacity(sig65.len() + ecdsa_der.len());
            combined.extend_from_slice(&sig65);
            combined.extend_from_slice(&ecdsa_der);
            assert_eq!(
                hybrid_id.verify(b"real-ksp-65-composite", &combined),
                Ok(())
            );
            drop(opened65);
            delete_ksp_named(&NCRYPT, &name65).expect("delete throwaway KSP ML-DSA-65");
        }

        /// Probes the real `WindowsIdentityBackend`: native TPM ML-DSA is
        /// deferred, software system storage (KSP or DPAPI) is available, and
        /// on CI runners without a TPM hybrid reports `NoHardware`.
        #[test]
        fn windows_pq_backend_probe_answers_cleanly_on_this_pc() {
            use crate::serving::{
                identity_custody::{
                    IdentityCustody, IdentityCustodyConfig, ProbeCancellation, ProbeOutcome,
                },
                identity_selection::{IdentityBuildKind, IdentityControls, InteractionMode},
            };

            let dir = tempfile::tempdir().unwrap();
            let backend = platform_windows_identity_backend(HardwareSigning::default());
            let custody = IdentityCustody::new(IdentityCustodyConfig::new(
                dir.path().to_path_buf(),
                "test",
                true,
                backend,
            ));
            let controls = IdentityControls {
                build: IdentityBuildKind::Release,
                strategy: None,
                software_store: None,
                interaction: InteractionMode::Interactive,
            };
            let ProbeOutcome::Completed(report) =
                custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
            else {
                panic!("expected completed probe");
            };
            assert!(matches!(
                report.capabilities.hardware_87,
                Some(CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::DeferredPlatformSupport,
                    ..
                })
            ));
            assert!(matches!(
                report.capabilities.hardware_65,
                Some(CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::DeferredPlatformSupport,
                    ..
                })
            ));
            if std::env::var("CI").is_ok_and(|ci| ci == "true") {
                assert!(
                    matches!(
                        report.capabilities.hybrid,
                        Some(CapabilityProbeResult::ConfirmedUnsupported {
                            reason: UnsupportedReason::NoHardware,
                            ..
                        })
                    ),
                    "expected NoHardware in Windows CI, got {:?}",
                    report.capabilities.hybrid
                );
                assert!(
                    matches!(
                        report.capabilities.software_system,
                        Some(CapabilityProbeResult::Available { .. })
                    ),
                    "expected KSP or DPAPI software system store available in Windows CI, got {:?}",
                    report.capabilities.software_system
                );
            } else {
                eprintln!(
                    "Windows PQ probe: hybrid={:?}, software_system={:?}",
                    report.capabilities.hybrid, report.capabilities.software_system
                );
            }
        }

        /// RAII guard for a throwaway PQ identity external key cleanup on physical TPM.
        struct ThrowawayPqIdentity {
            backend: Arc<dyn IdentityBackend>,
            storage: StorageReference,
        }

        impl Drop for ThrowawayPqIdentity {
            fn drop(&mut self) {
                if let Err(err) = self.backend.delete_external(&self.storage) {
                    eprintln!(
                        "throwaway Windows PQ identity {:?} left: {err}",
                        self.storage
                    );
                }
            }
        }

        /// Physical TPM 2.0 smoke test for `WindowsIdentityBackend` hybrid
        /// create -> verify -> install -> restart -> sign -> verify -> cleanup.
        /// Touches this user's real TPM, so runs only by hand:
        /// `cargo nextest run --lib --run-ignored only -E 'test(windows_pq_hybrid_physical_tpm)'`.
        #[test]
        #[ignore = "touches this user's TPM 2.0 via CNG"]
        fn windows_pq_hybrid_physical_tpm_create_restart_sign_and_delete() {
            use crate::serving::{
                identity_custody::{
                    IdentityCustody, IdentityCustodyConfig, InstallMode, PrepareRequest,
                },
                identity_selection::SelectedTarget,
            };

            let dir = tempfile::tempdir().unwrap();
            let backend = platform_windows_identity_backend(HardwareSigning::default());
            let custody = IdentityCustody::new(IdentityCustodyConfig::new(
                dir.path().to_path_buf(),
                "smoke",
                true,
                Arc::clone(&backend),
            ));
            let prepared = custody
                .prepare(PrepareRequest {
                    target: SelectedTarget::Hybrid,
                    grants_consent: None,
                })
                .expect("prepare Windows physical TPM hybrid");
            let storage = prepared.marker().storage.clone();
            let _cleanup = ThrowawayPqIdentity {
                backend: Arc::clone(&backend),
                storage: storage.clone(),
            };
            let verified = custody.verify(prepared).expect("verify hybrid");
            let installed = custody
                .install(verified, InstallMode::FirstUse)
                .expect("install hybrid");
            let fp = installed.loaded.fingerprint();
            drop(installed);
            drop(custody);

            let restarted = IdentityCustody::new(IdentityCustodyConfig::new(
                dir.path().to_path_buf(),
                "smoke",
                true,
                Arc::clone(&backend),
            ));
            let loaded = restarted.load().expect("reload physical TPM hybrid");
            assert_eq!(loaded.fingerprint(), fp);
            let sig = loaded
                .signer
                .sign(b"physical-windows-hybrid-smoke")
                .unwrap();
            assert_eq!(
                loaded
                    .identity()
                    .verify(b"physical-windows-hybrid-smoke", &sig),
                Ok(())
            );
            drop(loaded);
            drop(restarted);
            backend
                .delete_external(&storage)
                .expect("delete throwaway hybrid");
        }

        /// A probe of this PC's TPM 2.0 answers, changing nothing: on a CI
        /// runner, which has none, CNG answers `NTE_DEVICE_NOT_READY` at
        /// once (#982).
        #[test]
        fn windows_tpm_probe_answers_cleanly_and_finds_none_in_ci() {
            let store = WindowsTpmKeyStore::new(&NCRYPT, HardwareSigning::default());
            let probed = store.probe();
            if std::env::var("CI").is_ok_and(|ci| ci == "true") {
                let answered =
                    ProviderHandle::open(&NCRYPT).and_then(|provider| provider.supports_p256());
                assert_eq!(answered, Err(NTE_DEVICE_NOT_READY));
                assert!(
                    matches!(
                        probed,
                        HardwareProbe::Unavailable(HardwareCause::NoHardware(_))
                    ),
                    "{probed:?}"
                );
            } else {
                // A developer's PC may answer anything: a TPM, none, or one
                // a network logon over SSH cannot reach.
                eprintln!("this PC's TPM 2.0 probes as {probed:?}");
            }
        }

        /// A key ref, its key deleted from this user's TPM once this is
        /// dropped, however the test holding it ends.
        struct Throwaway {
            store: Arc<dyn HardwareKeyStore>,
            key_ref: HardwareKeyRef,
        }

        impl Drop for Throwaway {
            fn drop(&mut self) {
                if let Err(error) = self.store.delete(&self.key_ref) {
                    eprintln!(
                        "the throwaway TPM 2.0 key {:?} is left: {error}",
                        self.key_ref
                    );
                }
            }
        }

        /// The hardware a Server on Windows is given makes a throwaway key
        /// in this PC's TPM 2.0, signs with it as `ring` verifies, opens it
        /// again, and deletes it, after which CNG keeps no key by its name.
        /// It touches this user's TPM, so it runs only by hand, on a PC with
        /// one: `cargo nextest run --lib --run-ignored only -E
        /// 'test(windows_tpm_store_makes)'`.
        #[test]
        #[ignore = "touches this user's TPM 2.0 via CNG"]
        fn windows_tpm_store_makes_opens_signs_and_deletes_a_key() {
            let store = crate::serving::platform_hardware_key_store(HardwareSigning::default());
            assert_eq!(store.probe(), HardwareProbe::Available);
            let (key_ref, signer) = store.create("smoke test").unwrap();
            let throwaway = Throwaway {
                store: Arc::clone(&store),
                key_ref: key_ref.clone(),
            };
            let public_key = signer.public_key().to_vec();
            assert_eq!(public_key.len(), 91);
            ring::signature::UnparsedPublicKey::new(
                &ring::signature::ECDSA_P256_SHA256_ASN1,
                &public_key[26..],
            )
            .verify(b"message", &signer.sign(b"message").unwrap())
            .expect("the signature verifies under the key");
            drop(signer);

            let opened = store.open(&key_ref).unwrap();
            assert_eq!(opened.public_key(), public_key);
            crate::pairing::IdentityMaterial::minted(opened).unwrap();

            store.delete(&key_ref).unwrap();
            let reopened = ProviderHandle::open(&NCRYPT)
                .unwrap()
                .open_key(&key_name(&item_named(&key_ref)))
                .err();
            assert_eq!(reopened, Some(NTE_BAD_KEYSET));
            assert!(matches!(
                store.open(&key_ref).err().unwrap(),
                HardwareError::PermanentRefusal(PermanentLossReason::WindowsKeyLost)
            ));
            drop(throwaway);
        }
    }
}
