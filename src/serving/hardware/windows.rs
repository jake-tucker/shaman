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

use super::{
    HardwareCause, HardwareError, HardwareKeyRef, HardwareKeyStore, HardwareProbe, HardwareSigning,
    PermanentLossReason, TPM,
    signer::{HandleFailure, HardwareSigner, SigningHandle},
};
use crate::{
    serving::{
        identity_store::ItemId,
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

/// Each status this store acts on, by the name Windows gives it.
const NAMED: [(SecurityStatus, &str); 16] = [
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

#[cfg(windows)]
const _: () = {
    use windows_sys::Win32::Security::Cryptography as C;
    assert!(NCRYPT_SILENT_FLAG == C::NCRYPT_SILENT_FLAG);
    assert!(NCRYPT_MACHINE_KEY_FLAG == C::NCRYPT_MACHINE_KEY_FLAG);
    assert!(NCRYPT_OVERWRITE_KEY_FLAG == C::NCRYPT_OVERWRITE_KEY_FLAG);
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
    /// named `name`, which the provider keeps only once it is finalized.
    fn create_persisted_key(
        &self,
        provider: RawHandle,
        algorithm: &Wide,
        name: &Wide,
        flags: u32,
    ) -> Result<RawHandle, SecurityStatus>;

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
        let raw = ncrypt.open_storage_provider(&Wide::new(PLATFORM_PROVIDER))?;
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
/// ECDSA on P-256: `BCRYPT_ECDSA_P256_ALGORITHM`.
const ECDSA_P256: &str = "ECDSA_P256";
/// An ECC public key, as `BCRYPT_ECCKEY_BLOB` and its point:
/// `BCRYPT_ECCPUBLIC_BLOB`.
const ECC_PUBLIC_BLOB: &str = "ECCPUBLICBLOB";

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
        let (algorithm, name) = (Wide::new(ECDSA_P256), Wide::new(name));
        let create = |flags| {
            self.0
                .ncrypt
                .create_persisted_key(self.0.raw, &algorithm, &name, flags)
        };
        let raw = match create(NCRYPT_SILENT_FLAG) {
            Err(NTE_BAD_FLAGS) => {
                tracing::warn!(
                    "the Platform Crypto Provider refused to create a key silently \
                     (NTE_BAD_FLAGS), so it is asked again without the silent flag"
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
        name: &Wide,
        flags: u32,
    ) -> Result<RawHandle, SecurityStatus> {
        let mut key = 0;
        // SAFETY: `provider` is an open provider handle, `key` a place for
        // the key's handle, and `algorithm` and `name` NUL-terminated
        // strings that outlive the call. No legacy key spec is asked for.
        answered(unsafe {
            windows_sys::Win32::Security::Cryptography::NCryptCreatePersistedKey(
                provider,
                &mut key,
                algorithm.as_ptr(),
                name.as_ptr(),
                0,
                flags,
            )
        })?;
        Ok(key)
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

#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, VecDeque},
        sync::Mutex,
    };

    use ring::{
        rand::SystemRandom,
        signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
    };

    use super::*;

    /// The CNG calls a [`FakeNCrypt`] can be made to fail.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Call {
        OpenStorageProvider,
        IsAlgSupported,
        CreatePersistedKey,
        FinalizeKey,
        OpenKey,
        ExportKey,
        SignHash,
        DeleteKey,
    }

    /// An object a [`FakeNCrypt`] handle is open on.
    enum Object {
        Provider,
        Key {
            name: Wide,
            /// The key's PKCS#8 bytes.
            key: Vec<u8>,
            finalized: bool,
        },
    }

    #[derive(Default)]
    struct FakeState {
        next_handle: RawHandle,
        /// Each handle open, and what on.
        open: HashMap<RawHandle, Object>,
        /// Handles no longer reaching their object, as after the machine
        /// slept: open still, until freed.
        stale: Vec<RawHandle>,
        /// Each key kept, by name, as its PKCS#8 bytes.
        kept: HashMap<Wide, Vec<u8>>,
        /// What the next calls of each kind answer, in turn, before they
        /// answer as CNG would.
        failing: HashMap<Call, VecDeque<SecurityStatus>>,
        /// Each call taking flags, and the flags it was given.
        flags: Vec<(Call, u32)>,
        /// Every call, in turn.
        calls: Vec<Call>,
        /// How many frees came of a handle not open: freed already, or
        /// freed by a delete.
        bad_frees: usize,
        /// Whether `NCryptCreatePersistedKey` refuses the silent flag, as
        /// Windows documents no such flag for it.
        refusing_silent_create: bool,
    }

    /// CNG's Platform Crypto Provider held in memory for tests: each key a
    /// software key, and every handle counted, so one left open or freed
    /// twice is seen. `ring` signs only messages, never a digest, so a
    /// fake key signs the digest it is given as its message: its signature
    /// verifies over the digest rather than the message it is of.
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

        /// How many handles are open.
        fn open_handles(&self) -> usize {
            self.state().open.len()
        }

        /// How many frees came of a handle not open.
        fn bad_frees(&self) -> usize {
            self.state().bad_frees
        }

        /// The names of the keys it keeps.
        fn kept(&self) -> Vec<String> {
            self.state().kept.keys().map(Wide::text).collect()
        }

        /// How many calls of the kind `call` it has been asked.
        fn calls(&self, call: Call) -> usize {
            self.state()
                .calls
                .iter()
                .filter(|made| **made == call)
                .count()
        }

        /// Each call taking flags, and the flags it was given.
        fn flags(&self) -> Vec<(Call, u32)> {
            self.state().flags.clone()
        }

        /// Leaves every handle open no longer reaching its object, as the
        /// machine sleeping does.
        fn invalidate_handles(&self) {
            let mut state = self.state();
            state.stale = state.open.keys().copied().collect();
        }

        /// Forgets every key it keeps, as a cleared TPM does.
        fn clear(&self) {
            self.state().kept.clear();
        }

        /// Has `NCryptCreatePersistedKey` refuse the silent flag
        /// (`NTE_BAD_FLAGS`).
        fn refuse_silent_create(&self) {
            self.state().refusing_silent_create = true;
        }

        /// Keeps another key by each name it keeps a key by, as another
        /// program making one in its place would.
        fn replace_keys(&self) {
            for key in self.state().kept.values_mut() {
                *key = rcgen::KeyPair::generate().unwrap().serialize_der();
            }
        }

        /// The call `call`, given `flags`, answering a failure queued for
        /// it, if any.
        fn called(&self, call: Call, flags: Option<u32>) -> Result<(), SecurityStatus> {
            let mut state = self.state();
            state.calls.push(call);
            if let Some(flags) = flags {
                state.flags.push((call, flags));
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

        /// The key `handle` is open on: its name, PKCS#8 bytes, and whether
        /// it is finalized.
        fn key_of(
            state: &FakeState,
            handle: RawHandle,
        ) -> Result<(Wide, Vec<u8>, bool), SecurityStatus> {
            if state.stale.contains(&handle) {
                return Err(NTE_INVALID_HANDLE);
            }
            match state.open.get(&handle) {
                Some(Object::Key {
                    name,
                    key,
                    finalized,
                }) => Ok((name.clone(), key.clone(), *finalized)),
                _ => Err(NTE_INVALID_HANDLE),
            }
        }

        /// Whether `handle` is open on a provider that still reaches it.
        fn provider_of(state: &FakeState, handle: RawHandle) -> Result<(), SecurityStatus> {
            match state.open.get(&handle) {
                Some(Object::Provider) if !state.stale.contains(&handle) => Ok(()),
                _ => Err(NTE_INVALID_HANDLE),
            }
        }
    }

    impl NCrypt for FakeNCrypt {
        fn open_storage_provider(&self, provider: &Wide) -> Result<RawHandle, SecurityStatus> {
            self.called(Call::OpenStorageProvider, None)?;
            assert_eq!(provider.text(), "Microsoft Platform Crypto Provider");
            Ok(Self::opened(&mut self.state(), Object::Provider))
        }

        fn is_alg_supported(
            &self,
            provider: RawHandle,
            algorithm: &Wide,
            flags: u32,
        ) -> Result<(), SecurityStatus> {
            self.called(Call::IsAlgSupported, Some(flags))?;
            Self::provider_of(&self.state(), provider)?;
            if algorithm.text() == "ECDSA_P256" {
                Ok(())
            } else {
                Err(NTE_NOT_SUPPORTED)
            }
        }

        fn create_persisted_key(
            &self,
            provider: RawHandle,
            algorithm: &Wide,
            name: &Wide,
            flags: u32,
        ) -> Result<RawHandle, SecurityStatus> {
            self.called(Call::CreatePersistedKey, Some(flags))?;
            let mut state = self.state();
            if state.refusing_silent_create && flags & NCRYPT_SILENT_FLAG != 0 {
                return Err(NTE_BAD_FLAGS);
            }
            Self::provider_of(&state, provider)?;
            assert_eq!(algorithm.text(), "ECDSA_P256");
            let key = rcgen::KeyPair::generate().unwrap().serialize_der();
            Ok(Self::opened(
                &mut state,
                Object::Key {
                    name: name.clone(),
                    key,
                    finalized: false,
                },
            ))
        }

        fn finalize_key(&self, key: RawHandle, flags: u32) -> Result<(), SecurityStatus> {
            self.called(Call::FinalizeKey, Some(flags))?;
            let mut state = self.state();
            let (name, bytes, _) = Self::key_of(&state, key)?;
            if state.kept.contains_key(&name) && flags & NCRYPT_OVERWRITE_KEY_FLAG == 0 {
                return Err(SecurityStatus::of(0x8009_000F)); // NTE_EXISTS
            }
            state.kept.insert(name, bytes);
            if let Some(Object::Key { finalized, .. }) = state.open.get_mut(&key) {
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
            self.called(Call::OpenKey, Some(flags))?;
            let mut state = self.state();
            Self::provider_of(&state, provider)?;
            let key = state.kept.get(name).cloned().ok_or(NTE_BAD_KEYSET)?;
            Ok(Self::opened(
                &mut state,
                Object::Key {
                    name: name.clone(),
                    key,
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
            self.called(Call::ExportKey, Some(flags))?;
            let (_, bytes, finalized) = Self::key_of(&self.state(), key)?;
            assert!(finalized, "only a finalized key is exported");
            assert_eq!(blob_type.text(), "ECCPUBLICBLOB");
            let spki = rcgen::PublicKeyData::subject_public_key_info(
                &rcgen::KeyPair::try_from(bytes.as_slice()).unwrap(),
            );
            let mut blob = 0x3153_4345_u32.to_le_bytes().to_vec();
            blob.extend(32_u32.to_le_bytes());
            blob.extend(&spki[27..]);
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
            self.called(Call::SignHash, Some(flags))?;
            let (_, bytes, _) = Self::key_of(&self.state(), key)?;
            assert_eq!(digest.len(), 32, "a SHA-256 digest is signed");
            let key = EcdsaKeyPair::from_pkcs8(
                &ECDSA_P256_SHA256_FIXED_SIGNING,
                &bytes,
                &SystemRandom::new(),
            )
            .unwrap();
            let signed = key.sign(&SystemRandom::new(), digest).unwrap();
            let written = signature
                .get_mut(..64)
                .ok_or(SecurityStatus::of(0x8009_0028))?;
            written.copy_from_slice(signed.as_ref());
            Ok(64)
        }

        fn delete_key(&self, key: RawHandle, flags: u32) -> Result<(), SecurityStatus> {
            self.called(Call::DeleteKey, Some(flags))?;
            let mut state = self.state();
            let (name, _, _) = Self::key_of(&state, key)?;
            state.kept.remove(&name);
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
            .create_persisted_key(provider.0.raw, &Wide::new(ECDSA_P256), &name, 0)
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

    /// Asserts that `signature` is `public_key`'s signature of `message`,
    /// as a [`FakeNCrypt`] key signs: over its SHA-256 digest, as its
    /// message.
    fn assert_fake_signed(public_key: &[u8], message: &[u8], signature: &[u8]) {
        let digest = ring::digest::digest(&ring::digest::SHA256, message);
        ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_ASN1,
            &public_key[26..],
        )
        .verify(digest.as_ref(), signature)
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

    /// What runs on this PC's own CNG. CI runs the probe on every Windows
    /// runner, which has no TPM.
    #[cfg(windows)]
    mod on_this_pc {
        use std::sync::Arc;

        use super::*;

        static NCRYPT: WindowsNCrypt = WindowsNCrypt;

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
                (ECDSA_P256, C::BCRYPT_ECDSA_P256_ALGORITHM),
                (ECC_PUBLIC_BLOB, C::BCRYPT_ECCPUBLIC_BLOB),
            ] {
                // SAFETY: each is a static NUL-terminated string.
                assert_eq!(Wide::new(ours).0, unsafe { wide_at(theirs) });
            }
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
