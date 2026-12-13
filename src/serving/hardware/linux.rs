//! This machine's TPM 2.0, as a Server on Linux keeps its identity key in
//! it (ADR-0096, ADR-0097): the key is made by the TPM under a storage root
//! key and never leaves it. The TPM answers its key wrapped, as a
//! `TPM2B_PRIVATE` only that TPM can load again under that storage key, and
//! the key's `TPM2B_PUBLIC`; the marker keeps both inline, beside which
//! storage key wrapped them, so nothing else on the machine keeps anything
//! of the key, and deleting it is deleting the marker.
//!
//! The storage key is the one the machine's own tools keep at `0x81000001`
//! where it is there and of the kind they keep, and otherwise the ECC P-256
//! key the TCG's template derives under the owner hierarchy, derived afresh
//! for each use and flushed after it. Nothing here makes anything persist
//! in the TPM: `TPM2_EvictControl` is never sent.
//!
//! The TPM is spoken to in raw TPM 2.0 frames, which `tpm2-protocol`
//! marshals, over a [`TpmTransport`]: `/dev/tpmrm0`, the kernel's resource
//! manager, on Linux. Everywhere else a stand-in answers in the TPM's
//! place, so what the store asks of a TPM, and what it makes of the TPM's
//! answers, is tested on every platform; `swtpm`, where it is installed,
//! answers as a real one does.

use std::{
    fmt,
    io::{self, Read},
    sync::Arc,
    time::Duration,
};

use anyhow::anyhow;
use shaman_identity::{
    AttemptGuard, COMPOSITE_LABEL, CanonicalIdentity, HardwareSigningJob, IdentityKind,
    IdentitySigner as PqIdentitySigner, JobFailure, ML_DSA_SEED_LEN, P256PublicKey,
    ScheduledSigner, SignError, SigningSchedulerConfig, SoftwareMlDsa65Signer,
    SoftwareMlDsa87Signer, composite_message_representative, generate_ml_dsa_seed,
};
use subtle::ConstantTimeEq as _;
use tpm2_protocol::{
    TpmMarshal, TpmSized, TpmUnmarshal, TpmWriter,
    basic::{TpmBuffer, TpmHandle, TpmUint16},
    data::{
        Tpm2bPrivate, Tpm2bPublic, TpmAlgId, TpmCc, TpmEccCurve, TpmRc, TpmRcBase, TpmRh, TpmSt,
        TpmaObject, TpmsAuthCommand, TpmsEccParms, TpmsEccPoint, TpmsKeyedhashParms,
        TpmsSchemeHash, TpmtEccScheme, TpmtKdfScheme, TpmtKeyedhashScheme, TpmtPublic,
        TpmtSigScheme, TpmtSymDef, TpmtTkHashcheck, TpmuAsymScheme, TpmuKeyedhashScheme,
        TpmuPublicId, TpmuPublicParms, TpmuSigScheme, TpmuSignature, TpmuSymKeyBits, TpmuSymMode,
    },
    frame::{
        TpmCreateCommand, TpmCreatePrimaryCommand, TpmFlushContextCommand, TpmFrame,
        TpmLoadCommand, TpmReadPublicCommand, TpmResponse, TpmSignCommand, TpmUnmarshalBody,
        TpmUnsealCommand, tpm_marshal_command,
    },
};
use zeroize::Zeroizing;

use super::{
    HardwareCause, HardwareError, HardwareKeyRef, HardwareKeyStore, HardwareProbe, HardwareSigning,
    LinuxTpmParentSrk, PermanentLossReason, TPM, linux_no_hardware_hint,
    signer::{BUSY_ATTEMPTS, HandleFailure, HardwareSigner, SigningHandle, wait_out_busy},
};
use crate::{
    secret_store::{ItemId, SecretStore, StoreUnavailable, Stored},
    serving::{
        identity_custody::{
            BackendCreateTarget, BackendCreatedKey, BackendError, IdentityBackend,
            PermanentLossCause, ProbeStepContext, ProbeStepTick,
        },
        identity_marker::StorageReference,
        identity_selection::{
            CapabilityProbeResult, CustodyBlockCause, PlatformStorageNames, ProbeTarget,
            UnsupportedReason,
        },
        p256_der::{ecdsa_der_from_rs, p256_spki_from_xy},
    },
    signer::IdentitySigner,
};

/// The TPM's device, through the kernel's resource manager, which flushes
/// whatever a process left loaded once it closes the device.
const DEVICE: &str = "/dev/tpmrm0";

/// How a store speaks to its TPM: one command frame written whole, one
/// response frame read whole.
pub(crate) trait TpmTransport: Send + 'static {
    /// The TPM's response frame to the command frame `command`.
    fn transceive(&mut self, command: &[u8]) -> io::Result<Vec<u8>>;

    /// Opens the TPM afresh, as the transport no longer reaches it: after
    /// the machine slept, or the TPM was reset.
    fn reopen(&mut self) -> io::Result<()>;
}

/// Where a store finds its TPM: what opens a [`TpmTransport`] to it.
pub(crate) trait TpmDevice: Send + Sync + 'static {
    type Transport: TpmTransport;

    /// A transport to the TPM, opened: a probe is this alone.
    fn open(&self) -> io::Result<Self::Transport>;
}

/// The most a TPM 2.0 frame holds, either way, as the kernel's TPM driver
/// buffers it.
const FRAME_CAPACITY: usize = 4096;
/// The bytes of a frame's header: its tag, its size, and its command or
/// response code.
const HEADER: usize = 10;

/// One whole response frame read from `reader`, however many reads it
/// comes in: the kernel answers a frame in one, a socket in as many as it
/// likes. A frame is as long as its header says, and never longer than a
/// TPM's buffer.
///
/// The scratch buffer is wrapped in [`Zeroizing`] and keeps its full
/// `FRAME_CAPACITY` length until drop so every byte read (including any tail
/// bytes past `size` or partial reads on error) is wiped before freeing.
fn read_frame(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut frame = Zeroizing::new(vec![0; FRAME_CAPACITY]);
    let mut read = 0;
    loop {
        let more = reader.read(&mut frame[read..])?;
        if more == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("the TPM's response ended after {read} bytes"),
            ));
        }
        read += more;
        if read < HEADER {
            continue;
        }
        let size = usize::try_from(u32::from_be_bytes(
            frame[2..6].try_into().expect("four bytes"),
        ))
        .unwrap_or(usize::MAX);
        if !(HEADER..=FRAME_CAPACITY).contains(&size) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("the TPM's response says it is {size} bytes long"),
            ));
        }
        if read >= size {
            // Copy only the exact frame bytes so `frame` keeps its full
            // `FRAME_CAPACITY` length and wipes every byte on drop.
            return Ok(frame[..size].to_vec());
        }
    }
}

/// What a TPM answered a command with in place of doing it: a TPM 2.0
/// response code.
#[derive(Clone, Copy, PartialEq, Eq)]
struct ResponseCode(u32);

impl ResponseCode {
    /// The response code it is, with whichever handle, session or parameter
    /// it names set aside: `None` where it is none the TCG defines.
    fn base(self) -> Option<TpmRcBase> {
        TpmRc::try_from(self.0).ok().map(|code| code.base())
    }

    /// Whether the TPM is busy, and may do as asked when asked again
    /// shortly.
    fn busy(self) -> bool {
        matches!(
            self.base(),
            Some(TpmRcBase::Retry | TpmRcBase::Testing | TpmRcBase::ObjectMemory)
        )
    }

    /// Whether the TPM keeps no object by a handle it was given.
    fn no_such_handle(self) -> bool {
        self.base() == Some(TpmRcBase::Handle)
    }

    /// Whether the TPM no longer has the key it was asked to use loaded:
    /// it keeps no object by its handle (`TPM_RC_HANDLE`), or none loaded
    /// there since it restarted (`TPM_RC_REFERENCE_H0`).
    fn key_unloaded(self) -> bool {
        matches!(
            self.base(),
            Some(TpmRcBase::Handle | TpmRcBase::ReferenceH0)
        )
    }
}

impl fmt::Display for ResponseCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.base() {
            Some(base) => write!(formatter, "{base} ({:#05x})", self.0),
            None => write!(formatter, "{:#010x}", self.0),
        }
    }
}

impl fmt::Debug for ResponseCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

/// Linux's `EIO`: the TPM's device failed under the process, as after the
/// machine slept.
const EIO: i32 = 5;
/// Linux's `ENODEV`: the TPM's device is gone from under the process, as
/// while its driver is reloaded.
const ENODEV: i32 = 19;

/// Linux's `ENOENT`, `EINVAL` and `EFAULT`, as the kernel's resource
/// manager fails a command's write with them: a key's handle it no longer
/// maps, or a key's context it could not load again after the TPM was
/// reset.
const ENOENT: i32 = 2;
const EINVAL: i32 = 22;
const EFAULT: i32 = 14;
/// Linux's `ENXIO`: the device has no TPM behind it.
const ENXIO: i32 = 6;

#[cfg(target_os = "linux")]
const _: () = assert!(
    EIO == libc::EIO
        && ENODEV == libc::ENODEV
        && ENOENT == libc::ENOENT
        && EINVAL == libc::EINVAL
        && EFAULT == libc::EFAULT
        && ENXIO == libc::ENXIO
);

/// Why a command was not done.
#[derive(Debug)]
enum TpmFailure {
    /// The TPM answered that it would not, as said.
    Answered(ResponseCode),
    /// The transport failed, as said.
    Io(io::Error),
    /// The TPM answered something that is no answer to the command.
    Unreadable(anyhow::Error),
}

impl TpmFailure {
    fn busy(&self) -> bool {
        matches!(self, Self::Answered(code) if code.busy())
    }

    /// Whether what the transport reaches no longer has the key loaded, so
    /// it is to be loaded again: the TPM no longer has it loaded at its
    /// handle (`TPM_RC_HANDLE`, `TPM_RC_REFERENCE_H0`), the device failed
    /// under the process (`EIO`, `ENODEV`), or the kernel's resource
    /// manager failed the command's write, as it does rather than pass
    /// such an answer on: `EINVAL` for a handle it no longer maps, and
    /// `ENOENT`, `EINVAL` or `EFAULT` for a key's context it could not load
    /// again after the TPM was reset.
    fn handle_lost(&self) -> bool {
        match self {
            Self::Answered(code) => code.key_unloaded(),
            Self::Io(error) => matches!(
                error.raw_os_error(),
                Some(EIO | ENODEV | ENOENT | EINVAL | EFAULT)
            ),
            Self::Unreadable(_) => false,
        }
    }
}

impl fmt::Display for TpmFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Answered(code) => write!(formatter, "it answered {code}"),
            Self::Io(error) => write!(formatter, "{DEVICE} failed: {error}"),
            Self::Unreadable(error) => write!(formatter, "{error:#}"),
        }
    }
}

/// What the store asked of the TPM, which some of the TPM's answers mean
/// something only of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Doing {
    ReadSrk,
    DeriveSrk,
    MakeKey,
    SealSeed,
    LoadKey,
    /// Load the key just made, which nothing records yet.
    LoadNewKey,
    LoadSealedSeed,
    /// Load the sealed seed just made, which nothing records yet.
    LoadNewSealedSeed,
    UnsealSeed,
    /// Unseal the sealed seed just made, which nothing records yet.
    UnsealNewSeed,
    Sign,
}

impl Doing {
    /// What was asked, as its user is told: "the TPM 2.0 could not ...".
    fn told(self) -> &'static str {
        match self {
            Self::ReadSrk => "read the storage key at 0x81000001",
            Self::DeriveSrk => "derive its storage root key",
            Self::MakeKey => "make a key",
            Self::SealSeed => "seal the ML-DSA-65 seed",
            Self::LoadKey => "load the key",
            Self::LoadNewKey => "load the key it made",
            Self::LoadSealedSeed => "load the sealed ML-DSA-65 seed",
            Self::LoadNewSealedSeed => "load the sealed ML-DSA-65 seed it made",
            Self::UnsealSeed => "unseal the ML-DSA-65 seed",
            Self::UnsealNewSeed => "unseal the ML-DSA-65 seed it made",
            Self::Sign => "sign",
        }
    }

    /// Whether a blob-integrity refusal during this operation proves a saved
    /// identity blob in `server-identity.json` is refused for good.
    const fn is_saved_blob_operation(self) -> bool {
        matches!(
            self,
            Self::LoadKey | Self::LoadSealedSeed | Self::UnsealSeed
        )
    }
}

/// The hardware error `failure` to `doing` is: by its kind, and, for a key
/// the TPM refuses, by what was asked, as a refusal of a key's blob means
/// the key is lost only where it is a key the marker records: a key just
/// made that will not load is no key lost, as nothing records it.
fn hardware_error(failure: TpmFailure, doing: Doing) -> HardwareError {
    if let TpmFailure::Answered(code) = &failure {
        match code.base() {
            Some(
                TpmRcBase::Integrity
                | TpmRcBase::Value
                | TpmRcBase::Private
                | TpmRcBase::Sensitive
                | TpmRcBase::Size,
            ) if doing.is_saved_blob_operation() => {
                tracing::warn!(
                    "the TPM 2.0 refuses the key for good, asked to {}: it answered {code}",
                    doing.told()
                );
                return HardwareError::PermanentRefusal(PermanentLossReason::LinuxTpmIntegrity);
            }
            Some(TpmRcBase::Lockout) => {
                tracing::info!("the TPM 2.0 could not {}: it answered {code}", doing.told());
                return HardwareError::FixableBlock(HardwareCause::TpmLockout);
            }
            _ if code.busy() => {
                tracing::warn!(
                    "the TPM 2.0 stayed busy, asked to {}: it answered {code}",
                    doing.told()
                );
                return HardwareError::FixableBlock(HardwareCause::TpmBusy);
            }
            _ => {}
        }
    }
    HardwareError::Transient(anyhow!("the TPM 2.0 could not {}: {failure}", doing.told()))
}

/// What the signing thread makes of a signature's failure: a key whose
/// handle the TPM no longer knows is loaded again, a busy TPM asked again
/// shortly, and anything else is as it is anywhere.
fn handle_failure(failure: TpmFailure) -> HandleFailure {
    if failure.busy() {
        HandleFailure::Busy(anyhow!("{failure}"))
    } else if failure.handle_lost() {
        HandleFailure::HandleLost(anyhow!("{failure}"))
    } else {
        HandleFailure::Failed(hardware_error(failure, Doing::Sign))
    }
}

/// The hardware error a TPM's device not opening is: refused to this user,
/// for its user to put right; not there (`ENOENT`), or with no TPM behind
/// it (`ENODEV`, `ENXIO`), so no hardware; and otherwise a failure that
/// may pass, and is no reason to keep a key in software.
fn device_error(error: &io::Error) -> HardwareError {
    if matches!(error.raw_os_error(), Some(ENODEV | ENXIO)) {
        return HardwareError::Unavailable(HardwareCause::NoHardware(format!(
            "{DEVICE} has no TPM behind it: {error}"
        )));
    }
    match error.kind() {
        io::ErrorKind::PermissionDenied => {
            HardwareError::FixableBlock(HardwareCause::LinuxTpmPermissionDenied)
        }
        io::ErrorKind::NotFound => {
            HardwareError::Unavailable(HardwareCause::NoHardware(format!("there is no {DEVICE}")))
        }
        _ => HardwareError::Transient(anyhow!("{DEVICE} could not be opened: {error}")),
    }
}

/// The persistent handle the machine's own tools keep a storage root key
/// at, as the TCG reserves it.
const PERSISTENT_SRK: u32 = 0x8100_0001;
/// What a storage root key at [`PERSISTENT_SRK`] must be to wrap a key
/// under, as `systemd` asks: a restricted decryption key bound to this TPM,
/// usable with its (empty) authorization.
/// `restricted | decrypt | fixedTPM | fixedParent | userWithAuth`.
const STORAGE_KEY: TpmaObject = TpmaObject::from_bits_truncate(0x0003_0052);
/// The TCG's ECC P-256 storage root key's attributes (TCG TPM v2.0
/// Provisioning Guidance §7.5.1): `fixedTPM | fixedParent |
/// sensitiveDataOrigin | userWithAuth | noDA | restricted | decrypt`.
const SRK_ATTRIBUTES: u32 = 0x0003_0472;
/// The identity key's attributes: an unrestricted signing key bound to this
/// TPM, made in it, usable with its (empty) authorization: `fixedTPM |
/// fixedParent | sensitiveDataOrigin | userWithAuth | noDA | sign`.
const KEY_ATTRIBUTES: u32 = 0x0004_0472;
/// The sealed ML-DSA-65 seed object's attributes: a keyed-hash sealed data
/// object bound to this TPM and its parent storage root key, carrying
/// caller-supplied sensitive data (`sensitiveDataOrigin` CLEAR), usable with
/// its (empty) authorization, exempt from DA lockout, and neither signing,
/// decrypting, nor restricted so `TPM2_Unseal` can unseal it:
/// `fixedTPM | fixedParent | userWithAuth | noDA`.
const SEALED_DATA_ATTRIBUTES: u32 = 0x0000_0452;

/// The TCG's ECC P-256 storage root key template (TCG TPM v2.0 Provisioning
/// Guidance §7.5.1), frozen, so the same owner seed always derives the same
/// key: SHA-256 names, AES-128-CFB protecting what it wraps, no scheme of
/// its own, and an empty `unique`.
fn srk_template() -> TpmtPublic {
    TpmtPublic {
        object_type: TpmAlgId::Ecc,
        name_alg: TpmAlgId::Sha256,
        object_attributes: TpmaObject::from_bits_truncate(SRK_ATTRIBUTES),
        auth_policy: TpmBuffer::new(),
        parameters: TpmuPublicParms::Ecc(TpmsEccParms {
            symmetric: TpmtSymDef {
                algorithm: TpmAlgId::Aes,
                key_bits: TpmuSymKeyBits::Aes(TpmUint16::new(128)),
                mode: TpmuSymMode::Aes(TpmAlgId::Cfb),
            },
            scheme: TpmtEccScheme::default(),
            curve_id: TpmEccCurve::NistP256,
            kdf: TpmtKdfScheme::default(),
        }),
        unique: TpmuPublicId::Ecc(TpmsEccPoint::default()),
    }
}

/// The identity key's template: an ECDSA P-256 signing key over SHA-256.
fn key_template() -> TpmtPublic {
    TpmtPublic {
        object_type: TpmAlgId::Ecc,
        name_alg: TpmAlgId::Sha256,
        object_attributes: TpmaObject::from_bits_truncate(KEY_ATTRIBUTES),
        auth_policy: TpmBuffer::new(),
        parameters: TpmuPublicParms::Ecc(TpmsEccParms {
            symmetric: TpmtSymDef::default(),
            scheme: TpmtEccScheme {
                scheme: TpmAlgId::Ecdsa,
                details: TpmuAsymScheme::Hash(TpmsSchemeHash {
                    hash_alg: TpmAlgId::Sha256,
                }),
            },
            curve_id: TpmEccCurve::NistP256,
            kdf: TpmtKdfScheme::default(),
        }),
        unique: TpmuPublicId::Ecc(TpmsEccPoint::default()),
    }
}

/// The sealed data object's template for wrapping the hybrid ML-DSA-65 seed
/// under the signing key's TPM storage parent: a `TPM_ALG_KEYEDHASH` object
/// with `TPM_ALG_NULL` scheme and `fixedTPM | fixedParent | userWithAuth | noDA`.
fn sealed_data_template() -> TpmtPublic {
    TpmtPublic {
        object_type: TpmAlgId::KeyedHash,
        name_alg: TpmAlgId::Sha256,
        object_attributes: TpmaObject::from_bits_truncate(SEALED_DATA_ATTRIBUTES),
        auth_policy: TpmBuffer::new(),
        parameters: TpmuPublicParms::KeyedHash(TpmsKeyedhashParms {
            scheme: TpmtKeyedhashScheme {
                scheme: TpmAlgId::Null,
                details: TpmuKeyedhashScheme::Null,
            },
        }),
        unique: TpmuPublicId::KeyedHash(TpmBuffer::new()),
    }
}

/// Validates that `public` is a TPM-bound keyed-hash sealed data object
/// compatible with `TPM2_Unseal` before asking the TPM to load it.
fn validate_sealed_public(public: &TpmtPublic) -> anyhow::Result<()> {
    if public.object_type != TpmAlgId::KeyedHash {
        anyhow::bail!("sealed seed object is not a keyed-hash object");
    }
    let TpmuPublicParms::KeyedHash(parms) = &public.parameters else {
        anyhow::bail!("sealed seed object does not carry keyed-hash parameters");
    };
    if parms.scheme.scheme != TpmAlgId::Null {
        anyhow::bail!("sealed seed object must use a null keyed-hash scheme");
    }
    if !matches!(&public.unique, TpmuPublicId::KeyedHash(_)) {
        anyhow::bail!("sealed seed object does not carry a keyed-hash unique digest");
    }
    let disallowed = TpmaObject::SIGN_ENCRYPT
        | TpmaObject::DECRYPT
        | TpmaObject::RESTRICTED
        | TpmaObject::SENSITIVE_DATA_ORIGIN;
    if (public.object_attributes.bits() & disallowed.bits()) != 0 {
        anyhow::bail!("sealed seed object has attributes incompatible with unsealing");
    }
    let required = TpmaObject::FIXED_TPM | TpmaObject::FIXED_PARENT | TpmaObject::USER_WITH_AUTH;
    if !public.object_attributes.contains(required) {
        anyhow::bail!("sealed seed object is missing required TPM parent-binding attributes");
    }
    Ok(())
}

/// Computes the exact wire frame length of `command` (with or without a
/// password session) and verifies it fits within [`FRAME_CAPACITY`].
fn checked_command_frame_len(command: &impl TpmFrame, authorized: bool) -> anyhow::Result<usize> {
    let mut scratch = Zeroizing::new(vec![0u8; FRAME_CAPACITY]);
    let mut writer = TpmWriter::new(&mut scratch);
    let session = [password()];
    let (tag, sessions): (_, &[TpmsAuthCommand]) = if authorized {
        (TpmSt::Sessions, &session)
    } else {
        (TpmSt::NoSessions, &[])
    };
    tpm_marshal_command(command, tag, sessions, &mut writer).map_err(|error| {
        anyhow!("TPM command exceeds {FRAME_CAPACITY}-byte frame limit: {error}")
    })?;
    let length = writer.len();
    if !(HEADER..=FRAME_CAPACITY).contains(&length) {
        anyhow::bail!(
            "TPM command length {length} falls outside {HEADER}..={FRAME_CAPACITY} bytes"
        );
    }
    Ok(length)
}

/// Checks that loading `(private, public)` via `TPM2_Load` fits within the
/// 4096-byte Linux kernel TPM frame capacity before sending anything to the TPM.
fn check_load_frame_bounds(private: &Tpm2bPrivate, public: &Tpm2bPublic) -> anyhow::Result<()> {
    let probe_cmd = TpmLoadCommand {
        handles: [TpmHandle::new(PERSISTENT_SRK)],
        in_private: *private,
        in_public: public.clone(),
    };
    let _ = checked_command_frame_len(&probe_cmd, true)?;
    Ok(())
}

/// Whether `public` is a storage root key a key can be wrapped under: an
/// ECC P-256 or RSA-2048 restricted decryption key bound to this TPM,
/// usable with its authorization.
fn is_storage_key(public: &TpmtPublic) -> bool {
    let kind = match (&public.object_type, &public.parameters) {
        (TpmAlgId::Ecc, TpmuPublicParms::Ecc(ecc)) => ecc.curve_id == TpmEccCurve::NistP256,
        (TpmAlgId::Rsa, TpmuPublicParms::Rsa(rsa)) => rsa.key_bits.value() == 2048,
        _ => false,
    };
    kind && public.object_attributes.contains(STORAGE_KEY)
        && !public.object_attributes.contains(TpmaObject::SIGN_ENCRYPT)
}

/// The DER SubjectPublicKeyInfo of the P-256 key `public` is, as a TPM
/// gives its point: each coordinate big-endian, which a TPM may give
/// without its leading zeros.
fn spki_of(public: &TpmtPublic) -> anyhow::Result<[u8; 91]> {
    let p256 = matches!(
        (&public.object_type, &public.parameters),
        (TpmAlgId::Ecc, TpmuPublicParms::Ecc(ecc)) if ecc.curve_id == TpmEccCurve::NistP256
    );
    let TpmuPublicId::Ecc(point) = &public.unique else {
        anyhow::bail!("the TPM 2.0 gave a public key that is not an ECC key's");
    };
    if !p256 {
        anyhow::bail!("the TPM 2.0 gave a public key that is not a P-256 key's");
    }
    Ok(p256_spki_from_xy(&scalar(&point.x)?, &scalar(&point.y)?))
}

/// The 32-byte big-endian P-256 scalar or coordinate `bytes` is, as a TPM
/// gives one, perhaps without its leading zeros.
fn scalar(bytes: &[u8]) -> anyhow::Result<[u8; 32]> {
    if bytes.len() > 32 {
        anyhow::bail!(
            "the TPM 2.0 gave a P-256 value of {} bytes, more than 32",
            bytes.len()
        );
    }
    let mut padded = [0; 32];
    padded[32 - bytes.len()..].copy_from_slice(bytes);
    Ok(padded)
}

/// `value`, as the TPM's wire carries it.
fn marshalled(value: &(impl TpmMarshal + TpmSized)) -> Vec<u8> {
    let mut bytes = vec![0; value.len()];
    let mut writer = TpmWriter::new(&mut bytes);
    value
        .marshal(&mut writer)
        .expect("a value marshals into a buffer of its own length");
    bytes
}

/// The one value of type `T` `bytes` holds, as the TPM's wire carries it.
fn unmarshalled<T: TpmUnmarshal>(bytes: &[u8]) -> anyhow::Result<T> {
    let (value, rest) = T::unmarshal(bytes).map_err(|error| anyhow!("{error}"))?;
    if !rest.is_empty() {
        anyhow::bail!("{} bytes follow it", rest.len());
    }
    Ok(value)
}

/// The authorization each command touching a key or the owner hierarchy is
/// sent with: the password session, with the empty password every object
/// here, and the owner hierarchy of a machine whose tools set none, has.
fn password() -> TpmsAuthCommand {
    TpmsAuthCommand {
        session_handle: TpmHandle::new(TpmRh::Pw.value()),
        ..TpmsAuthCommand::default()
    }
}

/// A TPM, as a store speaks to it, command by command.
struct Tpm<T: TpmTransport> {
    transport: T,
}

impl<T: TpmTransport> Tpm<T> {
    fn new(transport: T) -> Self {
        Self { transport }
    }

    /// Marshals a `TPM2_Create` command that seals `seed` under `parent`
    /// directly into a [`Zeroizing<Vec<u8>>`] frame without ever placing the
    /// plaintext seed into a non-zeroizing `TpmBuffer` on the stack.
    fn marshal_seal_seed_frame(
        parent: u32,
        seed: &[u8; ML_DSA_SEED_LEN],
    ) -> Result<(Zeroizing<Vec<u8>>, usize), TpmFailure> {
        let mut frame = Zeroizing::new(vec![0u8; FRAME_CAPACITY]);
        let length = {
            let mut writer = TpmWriter::new(&mut frame);
            let write_err = |error: tpm2_protocol::TpmError| {
                TpmFailure::Unreadable(anyhow!(
                    "the TPM2_Create seal command could not be written: {error}"
                ))
            };
            // Command header: tag (Sessions), placeholder size, commandCode (Create).
            TpmSt::Sessions.marshal(&mut writer).map_err(write_err)?;
            writer.write_bytes(&0u32.to_be_bytes()).map_err(write_err)?;
            TpmCc::Create.marshal(&mut writer).map_err(write_err)?;
            // Handle area: parentHandle.
            TpmHandle::new(parent)
                .marshal(&mut writer)
                .map_err(write_err)?;
            // Authorization area: 4-byte size + password session.
            let auth = password();
            let auth_size = u32::try_from(auth.len())
                .map_err(|_| TpmFailure::Unreadable(anyhow!("authorization area size overflow")))?;
            writer
                .write_bytes(&auth_size.to_be_bytes())
                .map_err(write_err)?;
            auth.marshal(&mut writer).map_err(write_err)?;
            // Parameter 1: inSensitive (TPM2B_SENSITIVE_CREATE) written directly
            // from `seed` without an intermediate TpmBuffer.
            let seed_len_u16 = u16::try_from(seed.len())
                .map_err(|_| TpmFailure::Unreadable(anyhow!("sealed seed length overflow")))?;
            let sensitive_inner_len = 2u16
                .checked_add(2)
                .and_then(|n| n.checked_add(seed_len_u16))
                .ok_or_else(|| {
                    TpmFailure::Unreadable(anyhow!("TPM2B_SENSITIVE_CREATE length overflow"))
                })?;
            writer
                .write_bytes(&sensitive_inner_len.to_be_bytes())
                .map_err(write_err)?;
            writer.write_bytes(&0u16.to_be_bytes()).map_err(write_err)?; // empty userAuth
            writer
                .write_bytes(&seed_len_u16.to_be_bytes())
                .map_err(write_err)?;
            writer.write_bytes(seed).map_err(write_err)?;
            // Parameter 2: inPublic (TPM2B_PUBLIC with sealed_data_template).
            let in_public = Tpm2bPublic {
                inner: sealed_data_template(),
            };
            in_public.marshal(&mut writer).map_err(write_err)?;
            // Parameter 3: outsideInfo (empty TPM2B_DATA).
            writer.write_bytes(&0u16.to_be_bytes()).map_err(write_err)?;
            // Parameter 4: creationPCR (empty TPML_PCR_SELECTION).
            writer.write_bytes(&0u32.to_be_bytes()).map_err(write_err)?;
            writer.len()
        };
        if !(HEADER..=FRAME_CAPACITY).contains(&length) {
            return Err(TpmFailure::Unreadable(anyhow!(
                "the TPM command length {length} falls outside {HEADER}..={FRAME_CAPACITY} bytes"
            )));
        }
        let size_u32 = u32::try_from(length)
            .map_err(|_| TpmFailure::Unreadable(anyhow!("the TPM command length overflowed")))?;
        frame[2..6].copy_from_slice(&size_u32.to_be_bytes());
        Ok((frame, length))
    }

    /// Transceives a pre-marshalled command frame, enforcing strict
    /// `HEADER..=FRAME_CAPACITY` bounds on both command and response and
    /// wrapping the response in [`Zeroizing`].
    fn transceive_raw(&mut self, command_frame: &[u8]) -> Result<Zeroizing<Vec<u8>>, TpmFailure> {
        if !(HEADER..=FRAME_CAPACITY).contains(&command_frame.len()) {
            return Err(TpmFailure::Unreadable(anyhow!(
                "the TPM command length {} falls outside {HEADER}..={FRAME_CAPACITY} bytes",
                command_frame.len()
            )));
        }
        let response = Zeroizing::new(
            self.transport
                .transceive(command_frame)
                .map_err(TpmFailure::Io)?,
        );
        if response.len() < HEADER {
            return Err(TpmFailure::Unreadable(anyhow!(
                "the TPM gave a response of {} bytes, too few to be one",
                response.len()
            )));
        }
        if response.len() > FRAME_CAPACITY {
            return Err(TpmFailure::Unreadable(anyhow!(
                "the TPM gave a response of {} bytes, exceeding {FRAME_CAPACITY}",
                response.len()
            )));
        }
        let declared_size = usize::try_from(u32::from_be_bytes(
            response[2..6].try_into().expect("four bytes"),
        ))
        .unwrap_or(usize::MAX);
        if declared_size != response.len() {
            return Err(TpmFailure::Unreadable(anyhow!(
                "the TPM response header declares {declared_size} bytes, but {} bytes were read",
                response.len()
            )));
        }
        let code = u32::from_be_bytes(response[6..HEADER].try_into().expect("four bytes"));
        if code != 0 {
            if response.len() != HEADER {
                return Err(TpmFailure::Unreadable(anyhow!(
                    "the TPM error response carried {} bytes instead of {HEADER}",
                    response.len()
                )));
            }
            return Err(TpmFailure::Answered(ResponseCode(code)));
        }
        Ok(response)
    }

    /// Sends `command` (with the password session where `authorized`) and
    /// returns the raw validated success response frame in a zeroizing buffer.
    ///
    /// Both the outgoing command frame and the incoming response frame are
    /// bounds-checked against `HEADER..=FRAME_CAPACITY` and wiped on drop so
    /// sealed/unsealed ML-DSA seeds never linger in heap buffers.
    fn ask_raw(
        &mut self,
        command: &impl TpmFrame,
        authorized: bool,
    ) -> Result<Zeroizing<Vec<u8>>, TpmFailure> {
        let unreadable = |what: &str, error: tpm2_protocol::TpmError| {
            TpmFailure::Unreadable(anyhow!("{what}: {error}"))
        };
        let mut frame = Zeroizing::new(vec![0; FRAME_CAPACITY]);
        let length = {
            let mut writer = TpmWriter::new(&mut frame);
            let session = [password()];
            let (tag, sessions): (_, &[TpmsAuthCommand]) = if authorized {
                (TpmSt::Sessions, &session)
            } else {
                (TpmSt::NoSessions, &[])
            };
            tpm_marshal_command(command, tag, sessions, &mut writer)
                .map_err(|error| unreadable("the command could not be written", error))?;
            writer.len()
        };
        self.transceive_raw(&frame[..length])
    }

    /// The TPM's answer to `command`, sent with the password session where
    /// it is `authorized`.
    fn ask<R: TpmUnmarshalBody>(
        &mut self,
        command: &impl TpmFrame,
        authorized: bool,
    ) -> Result<R, TpmFailure> {
        let response = self.ask_raw(command, authorized)?;
        TpmResponse::cast(&response)
            .and_then(TpmResponse::unmarshal::<R>)
            .map_err(|error| {
                TpmFailure::Unreadable(anyhow!("the TPM's response could not be read: {error}"))
            })
    }

    /// The public area of the object at `handle`.
    fn read_public(&mut self, handle: u32) -> Result<TpmtPublic, TpmFailure> {
        let response: tpm2_protocol::frame::TpmReadPublicResponse = self.ask(
            &TpmReadPublicCommand {
                handles: [TpmHandle::new(handle)],
            },
            false,
        )?;
        Ok(response.out_public.inner)
    }

    /// The handle of the storage root key the TCG's template derives under
    /// the owner hierarchy, loaded until it is flushed.
    fn derive_srk(&mut self) -> Result<u32, TpmFailure> {
        let response: tpm2_protocol::frame::TpmCreatePrimaryResponse = self.ask(
            &TpmCreatePrimaryCommand {
                handles: [TpmHandle::new(TpmRh::Owner.value())],
                in_public: Tpm2bPublic {
                    inner: srk_template(),
                },
                ..TpmCreatePrimaryCommand::default()
            },
            true,
        )?;
        Ok(response.handles[0].value())
    }

    /// A new identity key made under `parent`: its wrapped private part,
    /// and its public part.
    fn create_key(&mut self, parent: u32) -> Result<(Tpm2bPrivate, Tpm2bPublic), TpmFailure> {
        let response: tpm2_protocol::frame::TpmCreateResponse = self.ask(
            &TpmCreateCommand {
                handles: [TpmHandle::new(parent)],
                in_sensitive: Default::default(),
                in_public: Tpm2bPublic {
                    inner: key_template(),
                },
                outside_info: TpmBuffer::new(),
                creation_pcr: Default::default(),
            },
            true,
        )?;
        Ok((response.out_private, response.out_public))
    }

    /// Seals `seed` (a 32-byte ML-DSA-65 seed) under `parent`, returning its
    /// wrapped `TPM2B_PRIVATE` and `TPM2B_PUBLIC` blobs.
    ///
    /// Marshals directly into a [`Zeroizing<Vec<u8>>`] frame so the plaintext
    /// seed is never copied into a non-zeroizing `TpmBuffer` on the stack.
    fn seal_seed(
        &mut self,
        parent: u32,
        seed: &[u8; ML_DSA_SEED_LEN],
    ) -> Result<(Tpm2bPrivate, Tpm2bPublic), TpmFailure> {
        let (frame, length) = Self::marshal_seal_seed_frame(parent, seed)?;
        let response = self.transceive_raw(&frame[..length])?;
        let parsed: tpm2_protocol::frame::TpmCreateResponse = TpmResponse::cast(&response)
            .and_then(TpmResponse::unmarshal)
            .map_err(|error| {
                TpmFailure::Unreadable(anyhow!(
                    "the TPM's seal response could not be read: {error}"
                ))
            })?;
        Ok((parsed.out_private, parsed.out_public))
    }

    /// Unseals the sensitive data object loaded at `handle`, copying the
    /// plaintext directly from the validated zeroizing response frame into a
    /// [`Zeroizing<Vec<u8>>`] so unsealed bytes never rest in an un-wiped buffer.
    fn unseal(&mut self, handle: u32) -> Result<Zeroizing<Vec<u8>>, TpmFailure> {
        let response = self.ask_raw(
            &TpmUnsealCommand {
                handles: [TpmHandle::new(handle)],
            },
            true,
        )?;
        let frame = TpmResponse::cast(&response).map_err(|error| {
            TpmFailure::Unreadable(anyhow!(
                "the TPM's unseal response could not be read: {error}"
            ))
        })?;
        frame.validate(TpmCc::Unseal).map_err(|error| {
            TpmFailure::Unreadable(anyhow!("the TPM's unseal response is invalid: {error}"))
        })?;
        let body = frame.body();
        let params = match frame.tag().map_err(|error| {
            TpmFailure::Unreadable(anyhow!("the TPM's unseal response tag is invalid: {error}"))
        })? {
            TpmSt::Sessions => {
                if body.len() < 4 {
                    return Err(TpmFailure::Unreadable(anyhow!(
                        "the TPM's unseal response is missing its parameter size"
                    )));
                }
                let param_len = usize::try_from(u32::from_be_bytes(
                    body[..4].try_into().expect("four bytes"),
                ))
                .unwrap_or(usize::MAX);
                let params_end = param_len.checked_add(4).ok_or_else(|| {
                    TpmFailure::Unreadable(anyhow!(
                        "the TPM's unseal parameter size ({param_len}) overflows response bounds"
                    ))
                })?;
                body.get(4..params_end).ok_or_else(|| {
                    TpmFailure::Unreadable(anyhow!(
                        "the TPM's unseal parameter size ({param_len}) exceeds the response body"
                    ))
                })?
            }
            TpmSt::NoSessions => body,
            other => {
                return Err(TpmFailure::Unreadable(anyhow!(
                    "the TPM's unseal response carried unexpected tag {other:?}"
                )));
            }
        };
        if params.len() < 2 {
            return Err(TpmFailure::Unreadable(anyhow!(
                "the TPM's unseal response is missing its data length"
            )));
        }
        let data_len = usize::from(u16::from_be_bytes([params[0], params[1]]));
        let expected_len = data_len.checked_add(2).ok_or_else(|| {
            TpmFailure::Unreadable(anyhow!(
                "the TPM's unseal data length ({data_len}) overflows parameter bounds"
            ))
        })?;
        if params.len() != expected_len {
            return Err(TpmFailure::Unreadable(anyhow!(
                "the TPM's unseal data length ({data_len}) does not match parameter length ({})",
                params.len() - 2
            )));
        }
        Ok(Zeroizing::new(params[2..].to_vec()))
    }

    /// The handle of the key `private` and `public` are, loaded under
    /// `parent` until it is flushed.
    fn load(
        &mut self,
        parent: u32,
        private: Tpm2bPrivate,
        public: Tpm2bPublic,
    ) -> Result<u32, TpmFailure> {
        let response: tpm2_protocol::frame::TpmLoadResponse = self.ask(
            &TpmLoadCommand {
                handles: [TpmHandle::new(parent)],
                in_private: private,
                in_public: public,
            },
            true,
        )?;
        Ok(response.handles[0].value())
    }

    /// The ECDSA signature `(r, s)` of `digest`, a SHA-256 digest, by the
    /// key loaded at `key`.
    fn sign(&mut self, key: u32, digest: &[u8]) -> Result<([u8; 32], [u8; 32]), TpmFailure> {
        let response: tpm2_protocol::frame::TpmSignResponse = self.ask(
            &TpmSignCommand {
                handles: [TpmHandle::new(key)],
                digest: TpmBuffer::try_from(digest)
                    .map_err(|error| TpmFailure::Unreadable(anyhow!("{error}")))?,
                in_scheme: TpmtSigScheme {
                    scheme: TpmAlgId::Ecdsa,
                    details: TpmuSigScheme::Hash(TpmsSchemeHash {
                        hash_alg: TpmAlgId::Sha256,
                    }),
                },
                // A digest the TPM did not make itself may be signed by an
                // unrestricted key without a ticket.
                validation: TpmtTkHashcheck {
                    tag: TpmSt::HashCheck,
                    hierarchy: TpmRh::Null,
                    digest: TpmBuffer::new(),
                },
            },
            true,
        )?;
        let TpmuSignature::Ecdsa(signature) = response.signature.signature else {
            return Err(TpmFailure::Unreadable(anyhow!(
                "the TPM 2.0 gave a signature that is not an ECDSA one"
            )));
        };
        let read = |value: &[u8]| scalar(value).map_err(TpmFailure::Unreadable);
        Ok((read(&signature.signature_r)?, read(&signature.signature_s)?))
    }

    /// Unloads the object at `handle`.
    fn flush(&mut self, handle: u32) -> Result<(), TpmFailure> {
        let _: tpm2_protocol::frame::TpmFlushContextResponse = self.ask(
            &TpmFlushContextCommand {
                handles: [],
                flush_handle: TpmHandle::new(handle),
            },
            false,
        )?;
        Ok(())
    }

    /// Unloads the object at `handle`, as one no longer needed: where the
    /// TPM does not, that is only logged.
    fn let_go(&mut self, handle: u32, what: &str) {
        if let Err(failure) = self.flush(handle) {
            tracing::debug!("the TPM 2.0 did not unload {what} at {handle:#010x}: {failure}");
        }
    }
}

/// `ask`'s answer, asking again a few times, `backoff` apart, while the TPM
/// answers that it is busy.
fn patiently<R>(
    backoff: Duration,
    mut ask: impl FnMut() -> Result<R, TpmFailure>,
) -> Result<R, TpmFailure> {
    let mut attempts = 1;
    loop {
        match ask() {
            Err(failure) if failure.busy() && attempts < BUSY_ATTEMPTS => {
                wait_out_busy(backoff, attempts);
                attempts += 1;
            }
            answered => return answered,
        }
    }
}

/// A storage root key a key is wrapped under, as loaded for a use.
enum Parent {
    /// The machine's own, at [`PERSISTENT_SRK`].
    Persistent,
    /// Derived for this use, at this handle, to be flushed after it.
    Transient(u32),
}

impl Parent {
    fn handle(&self) -> u32 {
        match self {
            Self::Persistent => PERSISTENT_SRK,
            Self::Transient(handle) => *handle,
        }
    }

    fn recorded(&self) -> LinuxTpmParentSrk {
        match self {
            Self::Persistent => LinuxTpmParentSrk::Persistent0x81000001,
            Self::Transient(_) => LinuxTpmParentSrk::TransientOwnerEccP256,
        }
    }

    /// Flushes it, where it was derived for this use.
    fn let_go(self, tpm: &mut Tpm<impl TpmTransport>) {
        if let Self::Transient(handle) = self {
            tpm.let_go(handle, "the storage root key it derived");
        }
    }
}

/// A key the TPM wrapped, as the marker keeps it.
#[derive(Clone)]
struct WrappedKey {
    parent_srk: LinuxTpmParentSrk,
    /// Its `TPM2B_PRIVATE`, as the TPM's wire carries it.
    private_blob: Vec<u8>,
    /// Its `TPM2B_PUBLIC`, as the TPM's wire carries it.
    public_blob: Vec<u8>,
}

impl WrappedKey {
    /// The key the marker's `key_ref` names: one of another platform's
    /// hardware is refused for good.
    fn named_by(key_ref: &HardwareKeyRef) -> Result<Self, HardwareError> {
        match key_ref {
            HardwareKeyRef::LinuxTpm {
                parent_srk,
                private_blob,
                public_blob,
            } => Ok(Self {
                parent_srk: *parent_srk,
                private_blob: private_blob.clone(),
                public_blob: public_blob.clone(),
            }),
            HardwareKeyRef::MacosSecureEnclave { .. } | HardwareKeyRef::WindowsTpm { .. } => Err(
                HardwareError::PermanentRefusal(PermanentLossReason::PlatformMismatch),
            ),
        }
    }

    fn key_ref(&self) -> HardwareKeyRef {
        HardwareKeyRef::LinuxTpm {
            parent_srk: self.parent_srk,
            private_blob: self.private_blob.clone(),
            public_blob: self.public_blob.clone(),
        }
    }

    /// Its blobs, read. Blobs that do not read as a TPM's `TPM2B_PRIVATE`
    /// and `TPM2B_PUBLIC` — or whose `TPM2_Load` command would overflow the
    /// 4096-byte kernel frame limit — are no key any TPM will load, however
    /// often it is asked, so the key is lost for good, as one the TPM refuses
    /// is (`LinuxTpmIntegrity`), and nothing is asked of the TPM: only a
    /// marker damaged since this store wrote it holds such blobs.
    fn blobs(&self) -> Result<(Tpm2bPrivate, Tpm2bPublic), HardwareError> {
        let read = || {
            let private = unmarshalled::<Tpm2bPrivate>(&self.private_blob)
                .map_err(|error| error.context("its private blob"))?;
            let public = unmarshalled::<Tpm2bPublic>(&self.public_blob)
                .map_err(|error| error.context("its public blob"))?;
            check_load_frame_bounds(&private, &public)?;
            Ok::<_, anyhow::Error>((private, public))
        };
        read().map_err(|error| {
            tracing::warn!("the marker's TPM 2.0 key cannot be read: {error:#}");
            HardwareError::PermanentRefusal(PermanentLossReason::LinuxTpmIntegrity)
        })
    }

    /// Its DER SubjectPublicKeyInfo.
    fn public_key(&self) -> Result<[u8; 91], HardwareError> {
        let (_, public) = self.blobs()?;
        spki_of(&public.inner).map_err(|error| {
            tracing::warn!("the marker's TPM 2.0 key is not a P-256 key: {error:#}");
            HardwareError::PermanentRefusal(PermanentLossReason::LinuxTpmIntegrity)
        })
    }
}

/// What the TPM keeps at [`PERSISTENT_SRK`].
enum AtPersistentSrk {
    StorageKey,
    OtherKey,
    Nothing,
}

/// What the TPM keeps at [`PERSISTENT_SRK`], as it reads now.
fn at_persistent_srk(
    tpm: &mut Tpm<impl TpmTransport>,
    backoff: Duration,
) -> Result<AtPersistentSrk, HardwareError> {
    match patiently(backoff, || tpm.read_public(PERSISTENT_SRK)) {
        Ok(public) if is_storage_key(&public) => Ok(AtPersistentSrk::StorageKey),
        Ok(_) => Ok(AtPersistentSrk::OtherKey),
        Err(TpmFailure::Answered(code)) if code.no_such_handle() => Ok(AtPersistentSrk::Nothing),
        Err(failure) => Err(hardware_error(failure, Doing::ReadSrk)),
    }
}

/// The storage root key the TCG's template derives, derived for this use.
fn derived_srk(
    tpm: &mut Tpm<impl TpmTransport>,
    backoff: Duration,
) -> Result<Parent, HardwareError> {
    patiently(backoff, || tpm.derive_srk())
        .map(Parent::Transient)
        .map_err(|failure| hardware_error(failure, Doing::DeriveSrk))
}

/// The storage root key a new key is to be wrapped under: the machine's own
/// at [`PERSISTENT_SRK`] where it is a storage key, and otherwise one
/// derived for this use.
fn parent_for_a_new_key(
    tpm: &mut Tpm<impl TpmTransport>,
    backoff: Duration,
) -> Result<Parent, HardwareError> {
    match at_persistent_srk(tpm, backoff)? {
        AtPersistentSrk::StorageKey => Ok(Parent::Persistent),
        AtPersistentSrk::OtherKey => {
            tracing::info!(
                "the TPM 2.0 key at 0x81000001 is no storage key, so a storage root key is \
                 derived in its place"
            );
            derived_srk(tpm, backoff)
        }
        AtPersistentSrk::Nothing => derived_srk(tpm, backoff),
    }
}

/// The storage root key `parent_srk` names, as it is now: the persistent
/// one gone, or no storage key any more, refuses the key for good.
fn parent_of_srk(
    tpm: &mut Tpm<impl TpmTransport>,
    parent_srk: LinuxTpmParentSrk,
    backoff: Duration,
) -> Result<Parent, HardwareError> {
    match parent_srk {
        LinuxTpmParentSrk::Persistent0x81000001 => match at_persistent_srk(tpm, backoff)? {
            AtPersistentSrk::StorageKey => Ok(Parent::Persistent),
            AtPersistentSrk::OtherKey => Err(srk_mismatch("is no storage key any more")),
            AtPersistentSrk::Nothing => Err(srk_mismatch("is gone")),
        },
        LinuxTpmParentSrk::TransientOwnerEccP256 => derived_srk(tpm, backoff),
    }
}

/// The storage root key `key` was wrapped under, as it is now: the
/// persistent one gone, or no storage key any more, refuses the key for
/// good.
fn parent_of(
    tpm: &mut Tpm<impl TpmTransport>,
    key: &WrappedKey,
    backoff: Duration,
) -> Result<Parent, HardwareError> {
    parent_of_srk(tpm, key.parent_srk, backoff)
}

/// The persistent storage root key a key was wrapped under refuses it for
/// good, as `why` says.
fn srk_mismatch(why: &str) -> HardwareError {
    tracing::warn!("the TPM 2.0 storage key at 0x81000001 the key was made under {why}");
    HardwareError::PermanentRefusal(PermanentLossReason::LinuxPersistentSrkMismatch)
}

/// The key `private` and `public` are, loaded under `parent`, which is
/// flushed again where it was derived for this: the key's handle, or why
/// not, as `doing` reads it.
fn load_under(
    tpm: &mut Tpm<impl TpmTransport>,
    parent: Parent,
    (private, public): (Tpm2bPrivate, Tpm2bPublic),
    backoff: Duration,
    doing: Doing,
) -> Result<u32, HardwareError> {
    let loaded = patiently(backoff, || {
        tpm.load(parent.handle(), private, public.clone())
    });
    parent.let_go(tpm);
    loaded.map_err(|failure| hardware_error(failure, doing))
}

/// `key`, loaded under the storage root key it was wrapped under: the
/// key's handle.
fn load_key(
    tpm: &mut Tpm<impl TpmTransport>,
    key: &WrappedKey,
    backoff: Duration,
) -> Result<u32, HardwareError> {
    let blobs = key.blobs()?;
    let parent = parent_of(tpm, key, backoff)?;
    load_under(tpm, parent, blobs, backoff, Doing::LoadKey)
}

/// A new key made in the TPM and loaded, wrapped under the storage root key
/// it resolves: the key as the marker keeps it, and its handle. A key made
/// that will not load is let go of, as nothing records it.
fn make_key(
    tpm: &mut Tpm<impl TpmTransport>,
    backoff: Duration,
) -> Result<(WrappedKey, u32), HardwareError> {
    let parent = parent_for_a_new_key(tpm, backoff)?;
    let (private, public) = match patiently(backoff, || tpm.create_key(parent.handle())) {
        Ok(made) => made,
        Err(failure) => {
            parent.let_go(tpm);
            return Err(hardware_error(failure, Doing::MakeKey));
        }
    };
    let key = WrappedKey {
        parent_srk: parent.recorded(),
        private_blob: marshalled(&private),
        public_blob: marshalled(&public),
    };
    let handle = load_under(tpm, parent, (private, public), backoff, Doing::LoadNewKey)?;
    Ok((key, handle))
}

/// A key loaded in the TPM, as its signing thread holds it: loaded again,
/// once the TPM is reopened, where the TPM no longer has it loaded, and
/// unloaded once nothing signs with it.
struct LoadedKey<T: TpmTransport> {
    tpm: Tpm<T>,
    key: WrappedKey,
    /// Its handle: none while a reload has failed, so the next signature
    /// loads it first rather than ask a handle that names nothing, or
    /// another's object.
    handle: Option<u32>,
    backoff: Duration,
}

impl<T: TpmTransport> SigningHandle for LoadedKey<T> {
    fn sign(&mut self, message: &[u8]) -> Result<Vec<u8>, HandleFailure> {
        let Some(handle) = self.handle else {
            return Err(HandleFailure::HandleLost(anyhow!(
                "the key is not loaded, as it did not load again when last asked"
            )));
        };
        let digest = ring::digest::digest(&ring::digest::SHA256, message);
        let (r, s) = self
            .tpm
            .sign(handle, digest.as_ref())
            .map_err(handle_failure)?;
        ecdsa_der_from_rs(&r, &s).map_err(|error| {
            HandleFailure::Failed(HardwareError::Transient(
                error.context("the TPM 2.0 gave a signature that is no P-256 one"),
            ))
        })
    }

    fn reopen(&mut self) -> Result<(), HardwareError> {
        // Where the TPM still knows the handle, it is let go of first; where
        // the device was reopened under it, the handle may name another's.
        if let Some(handle) = self.handle.take() {
            self.tpm.let_go(handle, "the key");
        }
        self.tpm
            .transport
            .reopen()
            .map_err(|error| device_error(&error))?;
        self.handle = Some(load_key(&mut self.tpm, &self.key, self.backoff)?);
        Ok(())
    }
}

impl<T: TpmTransport> Drop for LoadedKey<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.handle {
            self.tpm.let_go(handle, "the key");
        }
    }
}

/// This machine's TPM 2.0, through the device `device` opens: the hardware
/// a Server on Linux keeps its identity key in.
pub(crate) struct LinuxTpmKeyStore<D: TpmDevice> {
    device: Arc<D>,
    signing: HardwareSigning,
}

impl<D: TpmDevice> LinuxTpmKeyStore<D> {
    /// The TPM `device` reaches, its keys signing as `signing` says.
    pub(crate) fn new(device: Arc<D>, signing: HardwareSigning) -> Self {
        Self { device, signing }
    }

    /// The TPM, its device opened.
    fn tpm(&self) -> Result<Tpm<D::Transport>, HardwareError> {
        self.device
            .open()
            .map(Tpm::new)
            .map_err(|error| device_error(&error))
    }

    /// What signs with the key loaded in `tpm` at `handle`.
    fn signer(
        &self,
        tpm: Tpm<D::Transport>,
        key: WrappedKey,
        handle: u32,
    ) -> Result<IdentitySigner, HardwareError> {
        let loaded = LoadedKey {
            tpm,
            key,
            handle: Some(handle),
            backoff: self.signing.busy_backoff,
        };
        // Once the loaded key is moved here, dropping it unloads the key.
        let public_key = loaded.key.public_key()?;
        let signer =
            HardwareSigner::spawn(move || Ok((public_key.to_vec(), loaded)), self.signing)?;
        IdentitySigner::new(signer).map_err(HardwareError::Transient)
    }
}

impl<D: TpmDevice> HardwareKeyStore for LinuxTpmKeyStore<D> {
    fn backend_name(&self) -> &'static str {
        TPM
    }

    /// Opens the device and closes it again, asking the TPM nothing.
    fn probe(&self) -> HardwareProbe {
        match self.device.open() {
            Ok(_) => HardwareProbe::Available,
            Err(error) => match device_error(&error) {
                HardwareError::FixableBlock(cause) => HardwareProbe::FixableBlock(cause),
                HardwareError::Unavailable(cause) => HardwareProbe::Unavailable(cause),
                other => HardwareProbe::Transient(other.to_string()),
            },
        }
    }

    /// A TPM shows its user nothing of the keys it wraps, so `label` is
    /// kept nowhere.
    fn create(&self, _label: &str) -> Result<(HardwareKeyRef, IdentitySigner), HardwareError> {
        let mut tpm = self.tpm()?;
        let (key, handle) = make_key(&mut tpm, self.signing.busy_backoff)?;
        let key_ref = key.key_ref();
        Ok((key_ref, self.signer(tpm, key, handle)?))
    }

    fn open(&self, key_ref: &HardwareKeyRef) -> Result<IdentitySigner, HardwareError> {
        let key = WrappedKey::named_by(key_ref)?;
        let mut tpm = self.tpm()?;
        let handle = load_key(&mut tpm, &key, self.signing.busy_backoff)?;
        self.signer(tpm, key, handle)
    }

    /// The TPM keeps nothing of the key once it is unloaded: the marker
    /// holds all of it, so deleting the marker deletes the key.
    fn delete(&self, key_ref: &HardwareKeyRef) -> Result<(), HardwareError> {
        WrappedKey::named_by(key_ref).map(|_| ())
    }
}

/// `/dev/tpmrm0`, opened for each use.
#[cfg(target_os = "linux")]
struct DevTpmRm0;

/// An open `/dev/tpmrm0`.
#[cfg(target_os = "linux")]
struct DevTpmRm0Transport(std::fs::File);

#[cfg(target_os = "linux")]
impl DevTpmRm0Transport {
    fn open() -> io::Result<Self> {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(DEVICE)
            .map(Self)
    }
}

#[cfg(target_os = "linux")]
impl TpmTransport for DevTpmRm0Transport {
    fn transceive(&mut self, command: &[u8]) -> io::Result<Vec<u8>> {
        use std::io::Write as _;
        self.0.write_all(command)?;
        read_frame(&mut self.0)
    }

    fn reopen(&mut self) -> io::Result<()> {
        *self = Self::open()?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl TpmDevice for DevTpmRm0 {
    type Transport = DevTpmRm0Transport;

    fn open(&self) -> io::Result<DevTpmRm0Transport> {
        DevTpmRm0Transport::open()
    }
}

/// The TPM 2.0 of the machine this Server runs on, at `/dev/tpmrm0`.
#[cfg(target_os = "linux")]
pub(crate) fn platform_linux_tpm(signing: HardwareSigning) -> Arc<dyn HardwareKeyStore> {
    Arc::new(LinuxTpmKeyStore::new(Arc::new(DevTpmRm0), signing))
}

// ---------------------------------------------------------------------------
// Post-quantum Linux IdentityBackend (#1136, ADR-0115, ADR-0116, Spec #1130)
//
// Seals the software ML-DSA-65 seed under the exact same TPM storage parent
// (`parent_srk`) as the TPM P-256 signing key, keeps all wrapped material
// inline in `StorageReference::LinuxHybrid`, unseals once per load, erases
// sensitive buffers on disposal, keeps standalone software ML-DSA-87 in
// Secret Service (while `IdentityCustody` handles consented owner-only files),
// and keeps headless hybrid use independent of any desktop keyring.
//
// Staged behind internal interfaces until cutover (#1146).
// ---------------------------------------------------------------------------

/// Human-readable storage label for Linux hybrid custody.
#[cfg_attr(not(test), allow(dead_code))]
const LINUX_HYBRID_STORAGE_LABEL: &str = "the TPM and TPM-sealed storage";
/// Human-readable storage label for Linux Secret Service software-only custody.
#[cfg_attr(not(test), allow(dead_code))]
const LINUX_SECRET_SERVICE_LABEL: &str = "the Secret Service keyring";

/// Validated TPM blobs extracted from [`StorageReference::LinuxHybrid`] before
/// opening the TPM.
#[cfg_attr(not(test), allow(dead_code))]
struct ParsedHybridBlobs {
    parent_srk: LinuxTpmParentSrk,
    p256_wrapped: WrappedKey,
    p256_private: Tpm2bPrivate,
    p256_public: Tpm2bPublic,
    p256_public_key: P256PublicKey,
    sealed_private: Tpm2bPrivate,
    sealed_public: Tpm2bPublic,
}

#[cfg_attr(not(test), allow(dead_code))]
impl ParsedHybridBlobs {
    /// Parses and validates all four inline TPM blobs, the P-256 curve point,
    /// the sealed keyed-hash template, and `TPM2_Load` frame bounds BEFORE
    /// touching `/dev/tpmrm0`.
    fn parse(
        parent_srk: LinuxTpmParentSrk,
        p256_private_blob: &[u8],
        p256_public_blob: &[u8],
        ml_dsa_65_sealed_private_blob: &[u8],
        ml_dsa_65_sealed_public_blob: &[u8],
    ) -> Result<Self, BackendError> {
        let parse = || -> anyhow::Result<Self> {
            let p256_private = unmarshalled::<Tpm2bPrivate>(p256_private_blob)
                .map_err(|error| error.context("P-256 private blob"))?;
            let p256_public = unmarshalled::<Tpm2bPublic>(p256_public_blob)
                .map_err(|error| error.context("P-256 public blob"))?;
            let spki = spki_of(&p256_public.inner)?;
            let p256_public_key = P256PublicKey::from_spki_der(&spki)
                .map_err(|error| anyhow!("P-256 public key is invalid: {error}"))?;
            check_load_frame_bounds(&p256_private, &p256_public)?;

            let sealed_private = unmarshalled::<Tpm2bPrivate>(ml_dsa_65_sealed_private_blob)
                .map_err(|error| error.context("sealed ML-DSA-65 private blob"))?;
            let sealed_public = unmarshalled::<Tpm2bPublic>(ml_dsa_65_sealed_public_blob)
                .map_err(|error| error.context("sealed ML-DSA-65 public blob"))?;
            validate_sealed_public(&sealed_public.inner)?;
            check_load_frame_bounds(&sealed_private, &sealed_public)?;

            let p256_wrapped = WrappedKey {
                parent_srk,
                private_blob: p256_private_blob.to_vec(),
                public_blob: p256_public_blob.to_vec(),
            };
            Ok(Self {
                parent_srk,
                p256_wrapped,
                p256_private,
                p256_public,
                p256_public_key,
                sealed_private,
                sealed_public,
            })
        };
        parse().map_err(|error| {
            tracing::warn!("the marker's Linux hybrid TPM blobs cannot be read: {error:#}");
            BackendError::Permanent {
                cause: PermanentLossCause::CorruptMaterial,
                detail: format!("invalid Linux hybrid TPM key material: {error:#}"),
            }
        })
    }
}

/// Converts a [`HardwareError`] into a [`BackendError`] for `create` and `open`.
///
/// Crucially, missing `/dev/tpmrm0` during `open` or explicit `create` maps to
/// `TemporarilyMissingDevice` (remediation + retry, preserving saved state)
/// rather than `Permanent` or `OsSupportLost`.
#[cfg_attr(not(test), allow(dead_code))]
fn hardware_error_to_backend(error: HardwareError, in_wsl: bool) -> BackendError {
    match error {
        HardwareError::PermanentRefusal(reason) => {
            let cause = match reason {
                PermanentLossReason::PlatformMismatch => PermanentLossCause::PlatformMismatch,
                PermanentLossReason::FingerprintMismatch => PermanentLossCause::FingerprintMismatch,
                PermanentLossReason::LinuxTpmIntegrity
                | PermanentLossReason::LinuxPersistentSrkMismatch
                | PermanentLossReason::MacosChipRefusal
                | PermanentLossReason::WindowsKeyLost => PermanentLossCause::HardwareRefusal,
            };
            BackendError::Permanent {
                cause,
                detail: reason.told().to_owned(),
            }
        }
        HardwareError::FixableBlock(cause) => {
            let block_cause = match cause {
                HardwareCause::LinuxTpmPermissionDenied => CustodyBlockCause::PermissionDenied,
                HardwareCause::TpmLockout => CustodyBlockCause::TpmLockout,
                HardwareCause::TpmBusy => CustodyBlockCause::Busy,
                _ => CustodyBlockCause::Transient,
            };
            BackendError::Blocked {
                cause: block_cause,
                detail: cause.told(),
                remediation: cause.remediation().to_owned(),
            }
        }
        HardwareError::Unavailable(cause) => BackendError::Blocked {
            cause: CustodyBlockCause::TemporarilyMissingDevice,
            detail: cause.told(),
            remediation: linux_no_hardware_hint(in_wsl).to_owned(),
        },
        HardwareError::Transient(err) => BackendError::Blocked {
            cause: CustodyBlockCause::Transient,
            detail: format!("{err:#}"),
            remediation: "Check the TPM at /dev/tpmrm0 and try again.".to_owned(),
        },
    }
}

/// Converts a [`HardwareError`] encountered while probing hybrid TPM support
/// into a [`CapabilityProbeResult`].
///
/// Only confirmed lack of TPM hardware (`NoHardware`) returns
/// `ConfirmedUnsupported` and permits automatic descent to software.
#[cfg_attr(not(test), allow(dead_code))]
fn hardware_error_to_probe(error: HardwareError, in_wsl: bool) -> CapabilityProbeResult {
    match error {
        HardwareError::Unavailable(cause @ HardwareCause::NoHardware(_)) => {
            CapabilityProbeResult::ConfirmedUnsupported {
                reason: UnsupportedReason::NoHardware,
                detail: cause.told(),
                remedy: Some(linux_no_hardware_hint(in_wsl).to_owned()),
            }
        }
        HardwareError::Unavailable(cause) => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::UnknownSupport,
            detail: cause.told(),
            remediation: linux_no_hardware_hint(in_wsl).to_owned(),
        },
        HardwareError::FixableBlock(cause) => {
            let block_cause = match cause {
                HardwareCause::LinuxTpmPermissionDenied => CustodyBlockCause::PermissionDenied,
                HardwareCause::TpmLockout => CustodyBlockCause::TpmLockout,
                HardwareCause::TpmBusy => CustodyBlockCause::Busy,
                _ => CustodyBlockCause::UnknownSupport,
            };
            CapabilityProbeResult::Blocked {
                cause: block_cause,
                detail: cause.told(),
                remediation: cause.remediation().to_owned(),
            }
        }
        HardwareError::PermanentRefusal(reason) => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::UnknownSupport,
            detail: reason.told().to_owned(),
            remediation: "Check the TPM at /dev/tpmrm0 and try again.".to_owned(),
        },
        HardwareError::Transient(err) => CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::UnknownSupport,
            detail: format!("{err:#}"),
            remediation: "Check the TPM at /dev/tpmrm0 and try again.".to_owned(),
        },
    }
}

/// Converts a hardware signing thread `anyhow::Error` into a [`SignError`].
///
/// Permanent TPM refusals (`TPM_RC_INTEGRITY`, `TPM_RC_VALUE`, missing or
/// replaced persistent SRK) and permanent software-component [`SignError`]s
/// become [`SignError::Permanent`] so `IdentityCustody`'s `WatchedSigner`
/// immediately invalidates the entire loaded hybrid identity (ADR-0116).
#[cfg_attr(not(test), allow(dead_code))]
fn sign_error_from_hardware_anyhow(error: anyhow::Error) -> SignError {
    if let Some(hw) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<HardwareError>())
    {
        match hw {
            HardwareError::PermanentRefusal(reason) => SignError::permanent(reason.told()),
            HardwareError::Transient(inner) => {
                if let Some(sign_err) = inner
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<SignError>())
                {
                    sign_err.clone()
                } else {
                    SignError::transient(hw.to_string())
                }
            }
            HardwareError::Unavailable(_) | HardwareError::FixableBlock(_) => {
                SignError::transient(hw.to_string())
            }
        }
    } else if let Some(sign_err) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<SignError>())
    {
        sign_err.clone()
    } else {
        SignError::transient(format!("{error:#}"))
    }
}

/// Formats the full error chain of a [`StoreUnavailable`] (preserving inner
/// causes wrapped by `anyhow::Context`, such as `SecretServiceStore::unopened`).
#[cfg_attr(not(test), allow(dead_code))]
fn store_unavailable_chain(error: &StoreUnavailable) -> String {
    let mut parts = vec![format!("{error:#}")];
    let mut current = std::error::Error::source(error);
    while let Some(source) = current {
        let text = source.to_string();
        if !parts.iter().any(|existing| existing.contains(&text)) {
            parts.push(text);
        }
        current = source.source();
    }
    parts.join(": ")
}

/// Returns whether a Secret Service error message indicates a locked keyring
/// or locked collection.
#[cfg_attr(not(test), allow(dead_code))]
fn is_secret_service_locked(message: &str) -> bool {
    message.contains("is locked")
        || message.contains("keeps the item locked")
        || message.contains("collection of it was locked")
}

/// Returns whether a Secret Service error message indicates a call timeout.
#[cfg_attr(not(test), allow(dead_code))]
fn is_secret_service_timeout(message: &str) -> bool {
    message.contains("did not answer within") || message.contains("yet to answer")
}

/// Returns whether a Secret Service error message confirms that no D-Bus
/// session bus or Secret Service daemon is available (e.g., headless Linux).
#[cfg_attr(not(test), allow(dead_code))]
fn is_secret_service_absent(message: &str) -> bool {
    message.contains("no D-Bus session bus")
        || message.contains("no Secret Service is running")
        || message.contains("could not tell where the D-Bus session bus is")
        || message.contains("could not connect to the D-Bus session bus")
        || message.contains("has no default collection")
        || message.contains("keeps nothing in")
}

#[cfg_attr(not(test), allow(dead_code))]
fn secret_service_error_to_backend(error: &StoreUnavailable) -> BackendError {
    let message = store_unavailable_chain(error);
    if is_secret_service_locked(&message) {
        BackendError::Blocked {
            cause: CustodyBlockCause::StoreLocked,
            detail: format!("the Secret Service keyring is locked: {message}"),
            remediation: "Unlock the Secret Service keyring and try again.".to_owned(),
        }
    } else if is_secret_service_timeout(&message) {
        BackendError::Blocked {
            cause: CustodyBlockCause::TimedOut,
            detail: format!("the Secret Service keyring did not answer in time: {message}"),
            remediation: "Check whether the Secret Service keyring is waiting on a prompt and try \
                          again."
                .to_owned(),
        }
    } else {
        BackendError::Blocked {
            cause: CustodyBlockCause::Transient,
            detail: format!("the Secret Service keyring is unavailable: {message}"),
            remediation: "Start and unlock the Secret Service keyring, or choose an owner-only \
                          file explicitly, and try again."
                .to_owned(),
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn secret_service_error_to_probe(error: &StoreUnavailable) -> CapabilityProbeResult {
    let message = store_unavailable_chain(error);
    if is_secret_service_locked(&message) {
        CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::StoreLocked,
            detail: format!("the Secret Service keyring is locked: {message}"),
            remediation: "Unlock the Secret Service keyring and try again.".to_owned(),
        }
    } else if is_secret_service_timeout(&message) {
        CapabilityProbeResult::TimedOut {
            detail: format!("the Secret Service keyring did not answer in time: {message}"),
        }
    } else if is_secret_service_absent(&message) {
        CapabilityProbeResult::ConfirmedUnsupported {
            reason: UnsupportedReason::NoPlatformStore,
            detail: format!("no Secret Service keyring is available ({message})"),
            remedy: Some(
                "Start a Secret Service keyring (such as GNOME Keyring or KWallet), or keep the \
                 identity in a consented owner-only file."
                    .to_owned(),
            ),
        }
    } else {
        CapabilityProbeResult::Blocked {
            cause: CustodyBlockCause::UnknownSupport,
            detail: format!("could not check the Secret Service keyring: {message}"),
            remediation: "Unlock or check the Secret Service keyring and try again.".to_owned(),
        }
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

/// Why unsealing the ML-DSA-65 seed under its TPM parent failed.
#[cfg_attr(not(test), allow(dead_code))]
enum UnsealSeedError {
    /// A TPM load or unseal command failed.
    Hardware(HardwareError),
    /// The TPM unsealed a payload whose byte length was not [`ML_DSA_SEED_LEN`].
    InvalidLength(String),
}

/// Loads `(sealed_private, sealed_public)` under `parent_handle`, calls
/// `TPM2_Unseal` once, flushes the transient sealed object handle immediately,
/// and validates the unsealed seed length (32 bytes).
#[cfg_attr(not(test), allow(dead_code))]
fn unseal_seed_under_parent(
    tpm: &mut Tpm<impl TpmTransport>,
    parent_handle: u32,
    sealed_private: Tpm2bPrivate,
    sealed_public: Tpm2bPublic,
    backoff: Duration,
    load_doing: Doing,
    unseal_doing: Doing,
) -> Result<Zeroizing<[u8; ML_DSA_SEED_LEN]>, UnsealSeedError> {
    let sealed_handle = patiently(backoff, || {
        tpm.load(parent_handle, sealed_private, sealed_public.clone())
    })
    .map_err(|failure| UnsealSeedError::Hardware(hardware_error(failure, load_doing)))?;

    let unsealed = patiently(backoff, || tpm.unseal(sealed_handle));
    tpm.let_go(sealed_handle, "the sealed ML-DSA-65 seed");

    let unsealed = unsealed
        .map_err(|failure| UnsealSeedError::Hardware(hardware_error(failure, unseal_doing)))?;
    let seed: [u8; ML_DSA_SEED_LEN] = unsealed.as_slice().try_into().map_err(|_| {
        UnsealSeedError::InvalidLength(format!(
            "TPM unsealed {} bytes for the ML-DSA-65 seed, expected {ML_DSA_SEED_LEN}",
            unsealed.len()
        ))
    })?;
    Ok(Zeroizing::new(seed))
}

/// A loaded Linux hybrid identity on its dedicated signing thread (ADR-0116):
/// holds the TPM P-256 signing handle alongside the once-unsealed in-memory
/// [`SoftwareMlDsa65Signer`] so both components are scheduled as one job under
/// one signing deadline and disposed together on drop.
///
/// On suspend/resume or TPM handle loss, [`Self::reopen`] reloads only the TPM
/// P-256 signing key under `parent_srk` without re-unsealing the ML-DSA-65 seed.
#[cfg_attr(not(test), allow(dead_code))]
struct LoadedHybridKey<T: TpmTransport> {
    p256: LoadedKey<T>,
    ml_dsa_65: SoftwareMlDsa65Signer,
}

#[cfg_attr(not(test), allow(dead_code))]
impl<T: TpmTransport> HardwareSigningJob for LoadedHybridKey<T> {
    fn sign_attempt(
        &mut self,
        message: &[u8],
        guard: &AttemptGuard,
    ) -> Result<Vec<u8>, JobFailure> {
        guard.check()?;
        let m_prime = composite_message_representative(message);
        // Sign with the TPM P-256 key first so busy/handle-lost/permanent TPM
        // errors surface before running software ML-DSA-65 signing.
        let ecdsa_der = self.p256.sign(&m_prime).map_err(|failure| match failure {
            HandleFailure::Busy(why) => JobFailure::Busy(format!("{why:#}")),
            HandleFailure::HandleLost(why) => JobFailure::HandleLost(format!("{why:#}")),
            HandleFailure::Failed(HardwareError::PermanentRefusal(reason)) => {
                JobFailure::Permanent(reason.told().to_owned())
            }
            HandleFailure::Failed(other) => JobFailure::Transient(other.to_string()),
        })?;
        guard.check()?;
        let mldsa_sig = self
            .ml_dsa_65
            .sign_with_context(&m_prime, COMPOSITE_LABEL)
            .map_err(JobFailure::from)?;
        let mut combined = Vec::with_capacity(mldsa_sig.len() + ecdsa_der.len());
        combined.extend_from_slice(&mldsa_sig);
        combined.extend_from_slice(&ecdsa_der);
        Ok(combined)
    }

    fn reopen(&mut self) -> Result<(), JobFailure> {
        // Reload only the TPM P-256 signing key; the ML-DSA-65 seed was
        // unsealed once at load time and remains in memory until disposal.
        self.p256.reopen().map_err(|err| match err {
            HardwareError::PermanentRefusal(reason) => {
                JobFailure::Permanent(reason.told().to_owned())
            }
            other => JobFailure::Transient(other.to_string()),
        })
    }
}

/// Spawns the dedicated bounded signing scheduler thread for a loaded Linux
/// hybrid identity and wraps it as a canonical [`PqIdentitySigner`].
#[cfg_attr(not(test), allow(dead_code))]
fn spawn_hybrid_signer<T: TpmTransport>(
    tpm: Tpm<T>,
    p256_wrapped: WrappedKey,
    p256_handle: u32,
    p256_public_key: P256PublicKey,
    ml_dsa_65: SoftwareMlDsa65Signer,
    signing: HardwareSigning,
    in_wsl: bool,
) -> Result<PqIdentitySigner, BackendError> {
    let identity = CanonicalIdentity::hybrid(ml_dsa_65.public_key_bytes(), p256_public_key);
    let loaded = LoadedHybridKey {
        p256: LoadedKey {
            tpm,
            key: p256_wrapped,
            handle: Some(p256_handle),
            backoff: signing.busy_backoff,
        },
        ml_dsa_65,
    };
    let config = SigningSchedulerConfig::default()
        .with_sign_timeout(signing.sign_timeout)
        .with_busy_backoff(signing.busy_backoff);
    let scheduled = ScheduledSigner::try_spawn_hardware(
        move || Ok((identity, loaded)),
        config,
        |err| {
            hardware_error_to_backend(
                HardwareError::Transient(anyhow!(err).context("start the key's signing thread")),
                in_wsl,
            )
        },
    )?;
    Ok(PqIdentitySigner::new(scheduled))
}

/// Linux post-quantum [`IdentityBackend`] implementation (#1136, Spec #1130):
///
/// - Defers native TPM ML-DSA-87 / ML-DSA-65 (`DeferredPlatformSupport`) without
///   touching hardware or requiring TPM ML-DSA support.
/// - Implements Linux hybrid custody (`StorageReference::LinuxHybrid`): TPM P-256
///   signing key + 32-byte ML-DSA-65 seed sealed under the exact same TPM storage
///   parent (`parent_srk`), all wrapped blobs persisted inline, unsealed once per
///   load, zeroized on disposal, independent of any desktop keyring.
/// - Implements standalone software ML-DSA-87 custody in the Linux Secret Service
///   keyring (`StorageReference::LinuxSecretService`), while `IdentityCustody`
///   handles consented owner-only files (`StorageReference::SoftwareFile`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct LinuxIdentityBackend<D: TpmDevice> {
    device: Arc<D>,
    signing: HardwareSigning,
    secret_store: Arc<dyn SecretStore>,
    in_wsl: bool,
}

#[cfg_attr(not(test), allow(dead_code))]
impl<D: TpmDevice> LinuxIdentityBackend<D> {
    pub(crate) fn new(
        device: Arc<D>,
        signing: HardwareSigning,
        secret_store: Arc<dyn SecretStore>,
        in_wsl: bool,
    ) -> Self {
        Self {
            device,
            signing,
            secret_store,
            in_wsl,
        }
    }

    fn open_tpm(&self) -> Result<Tpm<D::Transport>, HardwareError> {
        self.device
            .open()
            .map(Tpm::new)
            .map_err(|error| device_error(&error))
    }

    /// Probes Linux hybrid custody end-to-end using temporary TPM objects under
    /// a single parent SRK: creates temporary P-256 key + seals/unseals a
    /// temporary 32-byte ML-DSA-65 seed under that same parent, signs and
    /// verifies `ctx.challenge()` across both hybrid components, and flushes
    /// every transient TPM handle without touching Secret Service or persistent
    /// TPM slots.
    fn probe_hybrid(&self, ctx: &mut ProbeStepContext<'_>) -> CapabilityProbeResult {
        if let Err(stopped) = check_probe_tick(ctx) {
            return stopped;
        }
        let mut tpm = match self.open_tpm() {
            Ok(tpm) => tpm,
            Err(err) => return hardware_error_to_probe(err, self.in_wsl),
        };
        if let Err(stopped) = check_probe_tick(ctx) {
            return stopped;
        }

        let backoff = self.signing.busy_backoff;
        let parent = match parent_for_a_new_key(&mut tpm, backoff) {
            Ok(parent) => parent,
            Err(err) => return hardware_error_to_probe(err, self.in_wsl),
        };

        if let Err(stopped) = check_probe_tick(ctx) {
            parent.let_go(&mut tpm);
            return stopped;
        }

        let (p256_private, p256_public) =
            match patiently(backoff, || tpm.create_key(parent.handle())) {
                Ok(created) => created,
                Err(failure) => {
                    parent.let_go(&mut tpm);
                    return hardware_error_to_probe(
                        hardware_error(failure, Doing::MakeKey),
                        self.in_wsl,
                    );
                }
            };

        if let Err(stopped) = check_probe_tick(ctx) {
            parent.let_go(&mut tpm);
            return stopped;
        }

        let seed = match generate_ml_dsa_seed() {
            Ok(seed) => seed,
            Err(err) => {
                parent.let_go(&mut tpm);
                return CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::Transient,
                    detail: format!("could not generate temporary ML-DSA-65 seed: {err}"),
                    remediation: "Check the operating system random source and try again."
                        .to_owned(),
                };
            }
        };

        let (sealed_private, sealed_public) =
            match patiently(backoff, || tpm.seal_seed(parent.handle(), &seed)) {
                Ok(sealed) => sealed,
                Err(failure) => {
                    parent.let_go(&mut tpm);
                    return hardware_error_to_probe(
                        hardware_error(failure, Doing::SealSeed),
                        self.in_wsl,
                    );
                }
            };

        if let Err(stopped) = check_probe_tick(ctx) {
            parent.let_go(&mut tpm);
            return stopped;
        }

        let unsealed_seed = match unseal_seed_under_parent(
            &mut tpm,
            parent.handle(),
            sealed_private,
            sealed_public,
            backoff,
            Doing::LoadNewSealedSeed,
            Doing::UnsealNewSeed,
        ) {
            Ok(unsealed) => unsealed,
            Err(UnsealSeedError::Hardware(hw_err)) => {
                parent.let_go(&mut tpm);
                return hardware_error_to_probe(hw_err, self.in_wsl);
            }
            Err(UnsealSeedError::InvalidLength(detail)) => {
                parent.let_go(&mut tpm);
                return CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::UnknownSupport,
                    detail,
                    remediation: "Check the TPM at /dev/tpmrm0 and try again.".to_owned(),
                };
            }
        };

        if !bool::from(unsealed_seed.ct_eq(seed.as_slice())) {
            parent.let_go(&mut tpm);
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: "the TPM unsealed different bytes than were sealed during probe".to_owned(),
                remediation: "Check the TPM at /dev/tpmrm0 and try again.".to_owned(),
            };
        }

        let p256_public_key = match spki_of(&p256_public.inner)
            .and_then(|spki| P256PublicKey::from_spki_der(&spki).map_err(anyhow::Error::new))
        {
            Ok(key) => key,
            Err(err) => {
                parent.let_go(&mut tpm);
                return CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::UnknownSupport,
                    detail: format!("the TPM produced an invalid P-256 public key: {err:#}"),
                    remediation: "Check the TPM at /dev/tpmrm0 and try again.".to_owned(),
                };
            }
        };

        if let Err(stopped) = check_probe_tick(ctx) {
            parent.let_go(&mut tpm);
            return stopped;
        }

        let p256_handle = match load_under(
            &mut tpm,
            parent,
            (p256_private, p256_public),
            backoff,
            Doing::LoadNewKey,
        ) {
            Ok(handle) => handle,
            Err(err) => return hardware_error_to_probe(err, self.in_wsl),
        };

        if let Err(stopped) = check_probe_tick(ctx) {
            tpm.let_go(p256_handle, "the probe P-256 key");
            return stopped;
        }

        let m_prime = composite_message_representative(ctx.challenge());
        let digest = ring::digest::digest(&ring::digest::SHA256, &m_prime);
        let p256_sig_result = patiently(backoff, || tpm.sign(p256_handle, digest.as_ref()));
        tpm.let_go(p256_handle, "the probe P-256 key");

        let (r, s) = match p256_sig_result {
            Ok(rs) => rs,
            Err(failure) => {
                return hardware_error_to_probe(hardware_error(failure, Doing::Sign), self.in_wsl);
            }
        };
        let ecdsa_der = match ecdsa_der_from_rs(&r, &s) {
            Ok(der) => der,
            Err(err) => {
                return CapabilityProbeResult::Blocked {
                    cause: CustodyBlockCause::UnknownSupport,
                    detail: format!("the TPM produced a malformed P-256 signature: {err:#}"),
                    remediation: "Check the TPM at /dev/tpmrm0 and try again.".to_owned(),
                };
            }
        };

        let ml_dsa_65 = SoftwareMlDsa65Signer::from_seed(&unsealed_seed);
        let identity = CanonicalIdentity::hybrid(ml_dsa_65.public_key_bytes(), p256_public_key);
        let mldsa_sig = match ml_dsa_65.sign_with_context(&m_prime, COMPOSITE_LABEL) {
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
        combined.extend_from_slice(&ecdsa_der);

        if let Err(err) = identity.verify(ctx.challenge(), &combined) {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: format!("temporary Linux hybrid challenge verification failed: {err}"),
                remediation: "Check the TPM at /dev/tpmrm0 and try again.".to_owned(),
            };
        }

        CapabilityProbeResult::Available {
            storage_label: LINUX_HYBRID_STORAGE_LABEL.to_owned(),
        }
    }

    /// Probes Secret Service availability for standalone software ML-DSA-87 by
    /// round-tripping and immediately deleting a temporary seed item, then
    /// verifying `ctx.challenge()`.
    fn probe_software_system(&self, ctx: &mut ProbeStepContext<'_>) -> CapabilityProbeResult {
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
        let item = ItemId::random();
        if let Err(err) = self.secret_store.put(
            &item,
            "Shaman identity capability probe (temporary)",
            seed.as_slice(),
        ) {
            return secret_service_error_to_probe(&err);
        }

        let read_result = if let Err(stopped) = check_probe_tick(ctx) {
            Err(stopped)
        } else {
            self.secret_store
                .get(&item)
                .map_err(|err| secret_service_error_to_probe(&err))
        };

        if let Err(err) = self.secret_store.delete(&item) {
            tracing::warn!("could not clean up temporary Secret Service probe item {item}: {err}");
        }

        let stored = match read_result {
            Ok(stored) => stored,
            Err(probe_err) => return probe_err,
        };
        let Stored::Found(bytes) = stored else {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: "the Secret Service keyring did not return the temporary probe item"
                    .to_owned(),
                remediation: "Check the Secret Service keyring and try again.".to_owned(),
            };
        };
        if !bool::from(bytes.as_slice().ct_eq(seed.as_slice())) {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: "the Secret Service keyring returned altered bytes for the probe item"
                    .to_owned(),
                remediation: "Check the Secret Service keyring and try again.".to_owned(),
            };
        }

        let signer = PqIdentitySigner::new(SoftwareMlDsa87Signer::from_seed(&seed));
        if let Err(err) = signer.self_check(ctx.challenge()) {
            return CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::UnknownSupport,
                detail: format!("software ML-DSA-87 probe verification failed: {err}"),
                remediation: "Try again.".to_owned(),
            };
        }

        CapabilityProbeResult::Available {
            storage_label: LINUX_SECRET_SERVICE_LABEL.to_owned(),
        }
    }

    /// Creates a new Linux hybrid identity: a TPM P-256 signing key and a fresh
    /// 32-byte ML-DSA-65 seed sealed under the exact same TPM storage parent.
    fn create_hybrid(&self) -> Result<BackendCreatedKey, BackendError> {
        let mut tpm = self
            .open_tpm()
            .map_err(|err| hardware_error_to_backend(err, self.in_wsl))?;
        let backoff = self.signing.busy_backoff;
        let parent = parent_for_a_new_key(&mut tpm, backoff)
            .map_err(|err| hardware_error_to_backend(err, self.in_wsl))?;
        let parent_srk = parent.recorded();

        let (p256_private, p256_public) =
            match patiently(backoff, || tpm.create_key(parent.handle())) {
                Ok(created) => created,
                Err(failure) => {
                    parent.let_go(&mut tpm);
                    return Err(hardware_error_to_backend(
                        hardware_error(failure, Doing::MakeKey),
                        self.in_wsl,
                    ));
                }
            };

        let seed = match generate_ml_dsa_seed() {
            Ok(seed) => seed,
            Err(err) => {
                parent.let_go(&mut tpm);
                return Err(BackendError::Blocked {
                    cause: CustodyBlockCause::Transient,
                    detail: format!("could not generate ML-DSA-65 seed: {err}"),
                    remediation: "Check the operating system random source and try again."
                        .to_owned(),
                });
            }
        };

        let (sealed_private, sealed_public) =
            match patiently(backoff, || tpm.seal_seed(parent.handle(), &seed)) {
                Ok(sealed) => sealed,
                Err(failure) => {
                    parent.let_go(&mut tpm);
                    return Err(hardware_error_to_backend(
                        hardware_error(failure, Doing::SealSeed),
                        self.in_wsl,
                    ));
                }
            };

        // Verify the sealed seed unseals cleanly under the exact same parent
        // before returning any blobs for durable persistence.
        let unsealed_seed = match unseal_seed_under_parent(
            &mut tpm,
            parent.handle(),
            sealed_private,
            sealed_public.clone(),
            backoff,
            Doing::LoadNewSealedSeed,
            Doing::UnsealNewSeed,
        ) {
            Ok(unsealed) => unsealed,
            Err(UnsealSeedError::Hardware(hw_err)) => {
                parent.let_go(&mut tpm);
                return Err(hardware_error_to_backend(hw_err, self.in_wsl));
            }
            Err(UnsealSeedError::InvalidLength(detail)) => {
                parent.let_go(&mut tpm);
                return Err(BackendError::Blocked {
                    cause: CustodyBlockCause::Transient,
                    detail,
                    remediation: "Check the TPM at /dev/tpmrm0 and try again.".to_owned(),
                });
            }
        };

        if !bool::from(unsealed_seed.ct_eq(seed.as_slice())) {
            parent.let_go(&mut tpm);
            return Err(BackendError::Blocked {
                cause: CustodyBlockCause::Transient,
                detail: "the TPM unsealed different seed bytes than were just sealed".to_owned(),
                remediation: "Check the TPM at /dev/tpmrm0 and try again.".to_owned(),
            });
        }

        let p256_public_key = match spki_of(&p256_public.inner)
            .and_then(|spki| P256PublicKey::from_spki_der(&spki).map_err(anyhow::Error::new))
        {
            Ok(key) => key,
            Err(err) => {
                parent.let_go(&mut tpm);
                return Err(BackendError::Blocked {
                    cause: CustodyBlockCause::Transient,
                    detail: format!("the TPM produced an invalid P-256 public key: {err:#}"),
                    remediation: "Check the TPM at /dev/tpmrm0 and try again.".to_owned(),
                });
            }
        };

        if let Err(err) = check_load_frame_bounds(&p256_private, &p256_public)
            .and_then(|()| check_load_frame_bounds(&sealed_private, &sealed_public))
        {
            parent.let_go(&mut tpm);
            return Err(BackendError::Blocked {
                cause: CustodyBlockCause::Transient,
                detail: format!("newly created TPM blobs exceed kernel frame bounds: {err:#}"),
                remediation: "Check the TPM at /dev/tpmrm0 and try again.".to_owned(),
            });
        }

        let p256_private_blob = marshalled(&p256_private);
        let p256_public_blob = marshalled(&p256_public);
        let ml_dsa_65_sealed_private_blob = marshalled(&sealed_private);
        let ml_dsa_65_sealed_public_blob = marshalled(&sealed_public);

        let p256_handle = load_under(
            &mut tpm,
            parent,
            (p256_private, p256_public),
            backoff,
            Doing::LoadNewKey,
        )
        .map_err(|err| hardware_error_to_backend(err, self.in_wsl))?;

        let ml_dsa_65 = SoftwareMlDsa65Signer::from_seed(&unsealed_seed);
        let p256_wrapped = WrappedKey {
            parent_srk,
            private_blob: p256_private_blob.clone(),
            public_blob: p256_public_blob.clone(),
        };
        let signer = spawn_hybrid_signer(
            tpm,
            p256_wrapped,
            p256_handle,
            p256_public_key,
            ml_dsa_65,
            self.signing,
            self.in_wsl,
        )?;
        let storage = StorageReference::LinuxHybrid {
            parent_srk,
            p256_private_blob,
            p256_public_blob,
            ml_dsa_65_sealed_private_blob,
            ml_dsa_65_sealed_public_blob,
        };
        Ok(BackendCreatedKey { storage, signer })
    }

    /// Opens an existing Linux hybrid identity from its inline blobs: validates
    /// all blobs locally first, resolves the recorded `parent_srk` once,
    /// unseals the ML-DSA-65 seed once under that parent, loads the P-256
    /// signing key under that exact same parent, flushes transient handles, and
    /// spawns the hybrid signing thread.
    fn open_hybrid(
        &self,
        parent_srk: LinuxTpmParentSrk,
        p256_private_blob: &[u8],
        p256_public_blob: &[u8],
        ml_dsa_65_sealed_private_blob: &[u8],
        ml_dsa_65_sealed_public_blob: &[u8],
    ) -> Result<PqIdentitySigner, BackendError> {
        // Parse and validate every blob and command frame bound BEFORE opening
        // `/dev/tpmrm0` so corrupt markers never send malformed blobs to the TPM.
        let parsed = ParsedHybridBlobs::parse(
            parent_srk,
            p256_private_blob,
            p256_public_blob,
            ml_dsa_65_sealed_private_blob,
            ml_dsa_65_sealed_public_blob,
        )?;

        let mut tpm = self
            .open_tpm()
            .map_err(|err| hardware_error_to_backend(err, self.in_wsl))?;
        let backoff = self.signing.busy_backoff;
        let parent = parent_of_srk(&mut tpm, parsed.parent_srk, backoff)
            .map_err(|err| hardware_error_to_backend(err, self.in_wsl))?;

        let unsealed_seed = match unseal_seed_under_parent(
            &mut tpm,
            parent.handle(),
            parsed.sealed_private,
            parsed.sealed_public,
            backoff,
            Doing::LoadSealedSeed,
            Doing::UnsealSeed,
        ) {
            Ok(seed) => seed,
            Err(UnsealSeedError::Hardware(hw_err)) => {
                parent.let_go(&mut tpm);
                return Err(hardware_error_to_backend(hw_err, self.in_wsl));
            }
            Err(UnsealSeedError::InvalidLength(detail)) => {
                parent.let_go(&mut tpm);
                return Err(BackendError::Permanent {
                    cause: PermanentLossCause::CorruptMaterial,
                    detail,
                });
            }
        };

        let ml_dsa_65 = SoftwareMlDsa65Signer::from_seed(&unsealed_seed);
        drop(unsealed_seed);

        let p256_handle = load_under(
            &mut tpm,
            parent,
            (parsed.p256_private, parsed.p256_public),
            backoff,
            Doing::LoadKey,
        )
        .map_err(|err| hardware_error_to_backend(err, self.in_wsl))?;

        spawn_hybrid_signer(
            tpm,
            parsed.p256_wrapped,
            p256_handle,
            parsed.p256_public_key,
            ml_dsa_65,
            self.signing,
            self.in_wsl,
        )
    }

    fn create_software_secret_service(
        &self,
        label: &str,
    ) -> Result<BackendCreatedKey, BackendError> {
        let (software_signer, seed) =
            SoftwareMlDsa87Signer::generate().map_err(|err| BackendError::Blocked {
                cause: CustodyBlockCause::Transient,
                detail: format!("could not generate software ML-DSA-87 key: {err}"),
                remediation: "Check the operating system random source and try again.".to_owned(),
            })?;
        let item = ItemId::random();
        self.secret_store
            .put(&item, label, seed.as_slice())
            .map_err(|err| secret_service_error_to_backend(&err))?;
        Ok(BackendCreatedKey {
            storage: StorageReference::LinuxSecretService { item },
            signer: PqIdentitySigner::new(ScheduledSigner::new_software(
                software_signer,
                SigningSchedulerConfig::default(),
            )),
        })
    }

    fn open_software_secret_service(
        &self,
        item: &ItemId,
    ) -> Result<PqIdentitySigner, BackendError> {
        match self
            .secret_store
            .get(item)
            .map_err(|err| secret_service_error_to_backend(&err))?
        {
            Stored::Found(bytes) => {
                let seed: Zeroizing<[u8; ML_DSA_SEED_LEN]> = Zeroizing::new(
                    bytes.as_slice().try_into().map_err(|_| BackendError::Permanent {
                        cause: PermanentLossCause::CorruptMaterial,
                        detail: format!(
                            "expected {ML_DSA_SEED_LEN}-byte ML-DSA-87 seed in Secret Service item \
                             {item}, found {} bytes",
                            bytes.len()
                        ),
                    })?,
                );
                Ok(PqIdentitySigner::new(ScheduledSigner::new_software(
                    SoftwareMlDsa87Signer::from_seed(&seed),
                    SigningSchedulerConfig::default(),
                )))
            }
            Stored::NoSuchItem => Err(BackendError::Permanent {
                cause: PermanentLossCause::KeyErased,
                detail: format!("the Secret Service keyring no longer keeps identity item {item}"),
            }),
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
impl<D: TpmDevice> IdentityBackend for LinuxIdentityBackend<D> {
    fn platform_names(&self) -> PlatformStorageNames {
        PlatformStorageNames {
            hardware: TPM.to_owned(),
            hybrid: LINUX_HYBRID_STORAGE_LABEL.to_owned(),
            software_system: LINUX_SECRET_SERVICE_LABEL.to_owned(),
            software_file: "an owner-only file in the data directory".to_owned(),
        }
    }

    fn is_supported_storage_platform(&self, storage: &StorageReference) -> bool {
        matches!(
            storage,
            StorageReference::LinuxHybrid { .. }
                | StorageReference::LinuxSecretService { .. }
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
                    detail: "native TPM ML-DSA signing is not used on Linux yet".to_owned(),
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
        label: &str,
    ) -> Result<BackendCreatedKey, BackendError> {
        match target {
            BackendCreateTarget::HardwareMlDsa87 | BackendCreateTarget::HardwareMlDsa65 => {
                Err(BackendError::Unsupported {
                    detail: "native TPM ML-DSA signing is not used on Linux yet".to_owned(),
                })
            }
            BackendCreateTarget::Hybrid => self.create_hybrid(),
            BackendCreateTarget::SoftwareSystem => self.create_software_secret_service(label),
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
                StorageReference::LinuxHybrid {
                    parent_srk,
                    p256_private_blob,
                    p256_public_blob,
                    ml_dsa_65_sealed_private_blob,
                    ml_dsa_65_sealed_public_blob,
                },
            ) => self.open_hybrid(
                *parent_srk,
                p256_private_blob,
                p256_public_blob,
                ml_dsa_65_sealed_private_blob,
                ml_dsa_65_sealed_public_blob,
            ),
            (IdentityKind::SoftwareMlDsa87, StorageReference::LinuxSecretService { item }) => {
                self.open_software_secret_service(item)
            }
            (
                _,
                StorageReference::LinuxHybrid { .. } | StorageReference::LinuxSecretService { .. },
            ) => Err(BackendError::Permanent {
                cause: PermanentLossCause::AlgorithmMismatch,
                detail: format!(
                    "Linux storage reference ({}) does not match declared identity {kind:?}",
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
            // All Linux hybrid material lives inline in server-identity.json;
            // nothing persists in the TPM or Secret Service.
            StorageReference::LinuxHybrid { .. } | StorageReference::SoftwareFile { .. } => Ok(()),
            StorageReference::LinuxSecretService { item } => self
                .secret_store
                .delete(item)
                .map_err(|err| secret_service_error_to_backend(&err)),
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

/// The post-quantum Linux [`IdentityBackend`] backed by `/dev/tpmrm0` for
/// hybrid identities and `secret_store` (Secret Service) for standalone
/// software ML-DSA-87.
///
/// Staged behind internal interfaces until cutover (#1146).
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub(crate) fn platform_linux_identity_backend(
    signing: HardwareSigning,
    secret_store: Arc<dyn SecretStore>,
) -> Arc<dyn IdentityBackend> {
    Arc::new(LinuxIdentityBackend::new(
        Arc::new(DevTpmRm0),
        signing,
        secret_store,
        crate::pairing::running_in_wsl(),
    ))
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, VecDeque},
        sync::Mutex,
    };

    use tpm2_protocol::{
        data::{
            Tpm2bSensitiveCreate, TpmCc, TpmsAuthResponse, TpmsRsaParms, TpmsSensitiveCreate,
            TpmsSignatureEcc, TpmtRsaScheme, TpmtSignature, TpmtTkCreation,
        },
        frame::{
            TpmCommand, TpmCreatePrimaryResponse, TpmCreateResponse, TpmFlushContextResponse,
            TpmLoadResponse, TpmReadPublicResponse, TpmSignResponse, TpmUnsealResponse,
            tpm_marshal_response,
        },
    };

    use super::*;
    use crate::{
        secret_store::{FakeSecretStore, NoSecretStore},
        serving::{
            hardware::HardwareSigning,
            identity_custody::{
                Clock, CustodyFailure, IdentityCustody, IdentityCustodyConfig, IdentityRecordState,
                InstallMode, OsChallengeSource, PrepareRequest, ProbeCancellation, ProbeOutcome,
                RecoveryDisposition,
            },
            identity_marker::IdentityMarker,
            identity_policy::{PqIdentityPolicy, SoftwareFallbackTier},
            identity_selection::{
                IdentityBuildKind, IdentityControls, InteractionMode, SelectedTarget,
                SelectionDecision, SoftwareStoreControl, StrategyControl,
            },
        },
    };

    /// Pure-Rust NIST P-256 raw-digest ECDSA signer for [`FakeTpm`] so
    /// `TPM2_Sign` signs the 32-byte SHA-256 digest directly (matching a real
    /// TPM 2.0 rather than double-hashing) and every signature verifies under
    /// `ring::signature::ECDSA_P256_SHA256_ASN1` and `shaman_identity`.
    mod fake_p256 {
        use ring::rand::{SecureRandom as _, SystemRandom};

        /// NIST P-256 field prime `p = 2^256 - 2^224 + 2^192 + 2^96 - 1` (little-endian limbs).
        const P: [u64; 4] = [
            0xffff_ffff_ffff_ffff,
            0x0000_0000_ffff_ffff,
            0x0000_0000_0000_0000,
            0xffff_ffff_0000_0001,
        ];
        /// `p - 2` for Fermat inversion mod `p`.
        const P_MINUS_2: [u64; 4] = [
            0xffff_ffff_ffff_fffd,
            0x0000_0000_ffff_ffff,
            0x0000_0000_0000_0000,
            0xffff_ffff_0000_0001,
        ];
        /// NIST P-256 group order `n` (little-endian limbs).
        const N: [u64; 4] = [
            0xf3b9_cac2_fc63_2551,
            0xbce6_faad_a717_9e84,
            0xffff_ffff_ffff_ffff,
            0xffff_ffff_0000_0000,
        ];
        /// `n - 2` for Fermat inversion mod `n`.
        const N_MINUS_2: [u64; 4] = [
            0xf3b9_cac2_fc63_254f,
            0xbce6_faad_a717_9e84,
            0xffff_ffff_ffff_ffff,
            0xffff_ffff_0000_0000,
        ];
        /// Base point `G.x`.
        const GX: [u64; 4] = [
            0xf4a1_3945_d898_c296,
            0x7703_7d81_2deb_33a0,
            0xf8bc_e6e5_63a4_40f2,
            0x6b17_d1f2_e12c_4247,
        ];
        /// Base point `G.y`.
        const GY: [u64; 4] = [
            0xcbb6_4068_37bf_51f5,
            0x2bce_3357_6b31_5ece,
            0x8ee7_eb4a_7c0f_9e16,
            0x4fe3_42e2_fe1a_7f9b,
        ];

        const ZERO: [u64; 4] = [0, 0, 0, 0];
        const ONE: [u64; 4] = [1, 0, 0, 0];
        const THREE: [u64; 4] = [3, 0, 0, 0];

        /// Point in Jacobian projective coordinates `(X, Y, Z)` representing
        /// affine `(X / Z^2, Y / Z^3)`. Using Jacobian coordinates avoids modular
        /// inversion during the 256-bit scalar multiplication loop (~300x faster).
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

        /// Jacobian doubling for P-256 (`a = -3`), zero inversions.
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

        /// Mixed Jacobian + affine `(gx, gy)` addition, zero inversions.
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

        /// Computes `k * G` and returns affine `(x, y)` using one single inversion.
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

    /// The commands a [`FakeTpm`] answers, and any other it refuses.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Command {
        ReadPublic,
        CreatePrimary,
        Create,
        Load,
        Unseal,
        Sign,
        FlushContext,
        Other(u32),
    }

    impl Command {
        fn of(code: TpmCc) -> Self {
            match code {
                TpmCc::ReadPublic => Self::ReadPublic,
                TpmCc::CreatePrimary => Self::CreatePrimary,
                TpmCc::Create => Self::Create,
                TpmCc::Load => Self::Load,
                TpmCc::Unseal => Self::Unseal,
                TpmCc::Sign => Self::Sign,
                TpmCc::FlushContext => Self::FlushContext,
                other => Self::Other(other.value()),
            }
        }
    }

    /// How a [`FakeTpm`]'s device fails to open.
    #[derive(Clone, Copy, Debug)]
    enum Refusal {
        Kind(io::ErrorKind),
        Errno(i32),
    }

    impl Refusal {
        fn error(self) -> io::Error {
            match self {
                Self::Kind(kind) => io::Error::from(kind),
                Self::Errno(errno) => io::Error::from_raw_os_error(errno),
            }
        }
    }

    /// How a [`FakeTpm`] fails a command, in place of answering it.
    #[derive(Clone, Copy, Debug)]
    enum Fault {
        /// The TPM answers this response code.
        Code(u32),
        /// The device fails with this `errno`.
        Errno(i32),
    }

    /// An object a [`FakeTpm`] keeps.
    #[derive(Clone)]
    enum Object {
        /// A storage key, which wraps what it makes under `seed`.
        Storage { seed: u64, public: TpmtPublic },
        /// A P-256 signing key, as its 32-byte big-endian private scalar.
        Signing {
            scalar: [u8; 32],
            public: TpmtPublic,
        },
        /// A sealed data (`TPM_ALG_KEYEDHASH`) object holding sealed bytes.
        Sealed { data: Vec<u8>, public: TpmtPublic },
        /// Any other key, which wraps nothing.
        Other { public: TpmtPublic },
    }

    impl Object {
        fn public(&self) -> &TpmtPublic {
            match self {
                Self::Storage { public, .. }
                | Self::Signing { public, .. }
                | Self::Sealed { public, .. }
                | Self::Other { public } => public,
            }
        }
    }

    #[derive(Default)]
    struct FakeState {
        /// What the owner hierarchy's storage keys wrap under; changed as
        /// the TPM is cleared.
        owner_seed: u64,
        /// The next seed handed out for a storage key made elsewhere.
        next_seed: u64,
        next_handle: u32,
        transient: HashMap<u32, Object>,
        persistent: HashMap<u32, Object>,
        /// What the next commands of each kind fail with, in turn, before
        /// they are answered.
        failing: HashMap<Command, VecDeque<Fault>>,
        /// What the next opens of the device fail with, in turn.
        refusing_opens: VecDeque<Refusal>,
        /// What the next reopens of the device fail with, in turn.
        refusing_reopens: VecDeque<Refusal>,
        /// Optional one-shot override for the next `TPM2_Unseal` output bytes.
        override_unseal_data: VecDeque<Vec<u8>>,
        /// Optional one-shot raw response frame override for the next command.
        raw_response_override: VecDeque<Vec<u8>>,
        /// Whether the TPM is reached through the kernel's resource
        /// manager, which fails a command naming a key it has no context
        /// of with `EINVAL`, rather than passing it to the TPM.
        resource_manager: bool,
        /// Every command, in turn, and whether it was authorized.
        calls: Vec<(Command, bool)>,
        /// The raw frame length of every command received.
        command_lengths: Vec<(Command, usize)>,
        /// The template each `CreatePrimary` and `Create` was given.
        templates: Vec<(Command, TpmtPublic)>,
        opens: usize,
        reopens: usize,
    }

    /// Tag byte inside [`FakeTpm`]'s wrapped private blob distinguishing an
    /// ECC P-256 signing key from a sealed `TPM_ALG_KEYEDHASH` data object.
    const FAKE_TAG_ECC_SIGNING: u8 = 0x01;
    const FAKE_TAG_SEALED_DATA: u8 = 0x02;

    fn sealed_unique_digest(seed: u64, data: &[u8]) -> TpmBuffer<64> {
        let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
        ctx.update(&seed.to_be_bytes());
        ctx.update(data);
        TpmBuffer::try_from(ctx.finish().as_ref()).unwrap()
    }

    /// A TPM 2.0 held in memory for tests, speaking real TPM 2.0 frames:
    /// each P-256 key signs raw SHA-256 digests directly (matching real TPM
    /// `TPM2_Sign`), each sealed `TPM_ALG_KEYEDHASH` object binds its sensitive
    /// data to its parent storage key's seed and `unique` digest, and a key or
    /// sealed blob made under another parent or before clearing fails to load.
    #[derive(Clone, Default)]
    struct FakeTpm(Arc<Mutex<FakeState>>);

    impl FakeTpm {
        fn new() -> Self {
            let tpm = Self::default();
            {
                let mut state = tpm.state();
                state.owner_seed = 1;
                state.next_seed = 100;
                state.next_handle = 0x8000_0000;
            }
            tpm
        }

        fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
            // A test's failed assertion on a signing thread is not to abort
            // the run as the key is unloaded after it.
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        fn fail_next(&self, command: Command, fault: Fault) {
            self.state()
                .failing
                .entry(command)
                .or_default()
                .push_back(fault);
        }

        fn refuse_open(&self, refusal: Refusal) {
            self.state().refusing_opens.push_back(refusal);
        }

        fn refuse_reopen(&self, refusal: Refusal) {
            self.state().refusing_reopens.push_back(refusal);
        }

        /// Reaches the TPM through the kernel's resource manager from now
        /// on, as `/dev/tpmrm0` does.
        fn behind_a_resource_manager(&self) {
            self.state().resource_manager = true;
        }

        /// How many commands of the kind were sent.
        fn calls(&self, command: Command) -> usize {
            self.state()
                .calls
                .iter()
                .filter(|(called, _)| *called == command)
                .count()
        }

        /// Every command sent, in turn.
        fn sent(&self) -> Vec<Command> {
            self.state()
                .calls
                .iter()
                .map(|(called, _)| *called)
                .collect()
        }

        fn templates(&self, command: Command) -> Vec<TpmtPublic> {
            self.state()
                .templates
                .iter()
                .filter(|(called, _)| *called == command)
                .map(|(_, template)| template.clone())
                .collect()
        }

        /// How many objects are loaded.
        fn loaded(&self) -> usize {
            self.state().transient.len()
        }

        /// Forgets every loaded object, as the TPM does after the machine
        /// slept or the TPM was reset.
        fn invalidate_handles(&self) {
            self.state().transient.clear();
        }

        /// Clears the TPM: what it wrapped before, it refuses.
        fn clear(&self) {
            let mut state = self.state();
            state.owner_seed += 1;
            state.transient.clear();
            state.persistent.clear();
        }

        /// Keeps a key of `template` at [`PERSISTENT_SRK`], as the machine's
        /// tools would, wrapping under a seed of its own where it is a
        /// storage key.
        fn persist(&self, template: TpmtPublic) {
            let mut state = self.state();
            state.next_seed += 1;
            let object = if template.object_attributes.contains(TpmaObject::DECRYPT) {
                Object::Storage {
                    seed: state.next_seed,
                    public: template,
                }
            } else {
                Object::Other { public: template }
            };
            state.persistent.insert(PERSISTENT_SRK, object);
        }

        fn unpersist(&self) {
            self.state().persistent.remove(&PERSISTENT_SRK);
        }

        fn override_next_unseal(&self, bytes: Vec<u8>) {
            self.state().override_unseal_data.push_back(bytes);
        }

        fn override_next_raw_response(&self, frame: Vec<u8>) {
            self.state().raw_response_override.push_back(frame);
        }

        /// The frame answering `command`, or the device's failure.
        fn answer(&self, command: &[u8]) -> io::Result<Vec<u8>> {
            assert!(
                (HEADER..=FRAME_CAPACITY).contains(&command.len()),
                "command frame length {} out of bounds",
                command.len()
            );
            let frame = TpmCommand::cast(command).expect("a well-formed command frame");
            let code = frame.cc().expect("a known command");
            let called = Command::of(code);
            let authorized = frame.tag().unwrap() == TpmSt::Sessions;
            let mut state = self.state();
            if let Some(raw) = state.raw_response_override.pop_front() {
                return Ok(raw);
            }
            if state.resource_manager
                && let Some(handle) = frame.handles().unwrap().get(..4)
            {
                let handle = u32::from_be_bytes(handle.try_into().unwrap());
                if handle >> 24 == 0x80 && !state.transient.contains_key(&handle) {
                    return Err(io::Error::from_raw_os_error(EINVAL));
                }
            }
            state.calls.push((called, authorized));
            state.command_lengths.push((called, command.len()));
            match state.failing.get_mut(&called).and_then(VecDeque::pop_front) {
                Some(Fault::Code(code)) => return Ok(refusal(code)),
                Some(Fault::Errno(errno)) => return Err(io::Error::from_raw_os_error(errno)),
                None => {}
            }
            Ok(match called {
                Command::ReadPublic => {
                    let asked: TpmReadPublicCommand = frame.unmarshal().unwrap();
                    match state.object(asked.handles[0].value()) {
                        Some(object) => answered(
                            &TpmReadPublicResponse {
                                handles: [],
                                out_public: Tpm2bPublic {
                                    inner: object.public().clone(),
                                },
                                name: TpmBuffer::new(),
                                qualified_name: TpmBuffer::new(),
                            },
                            authorized,
                        ),
                        None => refusal(TPM_RC_HANDLE_1),
                    }
                }
                Command::CreatePrimary => {
                    let asked: TpmCreatePrimaryCommand = frame.unmarshal().unwrap();
                    assert_eq!(asked.handles[0].value(), TpmRh::Owner.value());
                    assert!(authorized, "the owner hierarchy is authorized");
                    state
                        .templates
                        .push((called, asked.in_public.inner.clone()));
                    let mut public = asked.in_public.inner;
                    public.unique = TpmuPublicId::Ecc(point_of(&new_key()));
                    let object = Object::Storage {
                        seed: state.owner_seed,
                        public: public.clone(),
                    };
                    let handle = state.load(object);
                    answered(
                        &TpmCreatePrimaryResponse {
                            handles: [TpmHandle::new(handle)],
                            out_public: Tpm2bPublic { inner: public },
                            creation_data: Default::default(),
                            creation_hash: TpmBuffer::new(),
                            creation_ticket: ticket(),
                            name: TpmBuffer::new(),
                        },
                        authorized,
                    )
                }
                Command::Create => {
                    let asked: TpmCreateCommand = frame.unmarshal().unwrap();
                    assert!(authorized, "the parent is authorized");
                    let Some(Object::Storage { seed, .. }) =
                        state.object(asked.handles[0].value()).cloned()
                    else {
                        return Ok(refusal(TPM_RC_HANDLE_1));
                    };
                    state
                        .templates
                        .push((called, asked.in_public.inner.clone()));
                    let mut public = asked.in_public.inner;
                    let wrapped = match public.object_type {
                        TpmAlgId::Ecc => {
                            let sensitive_data: &[u8] = &asked.in_sensitive.inner.data;
                            if !sensitive_data.is_empty()
                                || !public
                                    .object_attributes
                                    .contains(TpmaObject::SENSITIVE_DATA_ORIGIN)
                            {
                                return Ok(refusal(TPM_RC_ATTRIBUTES_1));
                            }
                            let scalar = new_key();
                            public.unique = TpmuPublicId::Ecc(point_of(&scalar));
                            [
                                seed.to_be_bytes().as_slice(),
                                &[FAKE_TAG_ECC_SIGNING],
                                &scalar,
                            ]
                            .concat()
                        }
                        TpmAlgId::KeyedHash => {
                            let sensitive_data = &*asked.in_sensitive.inner.data;
                            if sensitive_data.is_empty() {
                                return Ok(refusal(TPM_RC_VALUE_1));
                            }
                            let disallowed = TpmaObject::SENSITIVE_DATA_ORIGIN
                                | TpmaObject::SIGN_ENCRYPT
                                | TpmaObject::DECRYPT
                                | TpmaObject::RESTRICTED;
                            if (public.object_attributes.bits() & disallowed.bits()) != 0 {
                                return Ok(refusal(TPM_RC_ATTRIBUTES_1));
                            }
                            let TpmuPublicParms::KeyedHash(parms) = &public.parameters else {
                                return Ok(refusal(TPM_RC_ATTRIBUTES_1));
                            };
                            if parms.scheme.scheme != TpmAlgId::Null {
                                return Ok(refusal(TPM_RC_SCHEME_1));
                            }
                            public.unique =
                                TpmuPublicId::KeyedHash(sealed_unique_digest(seed, sensitive_data));
                            [
                                seed.to_be_bytes().as_slice(),
                                &[FAKE_TAG_SEALED_DATA],
                                sensitive_data,
                            ]
                            .concat()
                        }
                        _ => return Ok(refusal(TPM_RC_ATTRIBUTES_1)),
                    };
                    answered(
                        &TpmCreateResponse {
                            handles: [],
                            out_private: TpmBuffer::try_from(wrapped.as_slice()).unwrap(),
                            out_public: Tpm2bPublic { inner: public },
                            creation_data: Default::default(),
                            creation_hash: TpmBuffer::new(),
                            creation_ticket: ticket(),
                        },
                        authorized,
                    )
                }
                Command::Load => {
                    let asked: TpmLoadCommand = frame.unmarshal().unwrap();
                    assert!(authorized, "the parent is authorized");
                    let Some(Object::Storage { seed, .. }) =
                        state.object(asked.handles[0].value()).cloned()
                    else {
                        return Ok(refusal(TPM_RC_HANDLE_1));
                    };
                    let private_bytes: &[u8] = &asked.in_private;
                    if private_bytes.len() < 9 {
                        return Ok(refusal(TPM_RC_INTEGRITY_1));
                    }
                    let (wrapped_under, tagged) = private_bytes.split_at(8);
                    let (&tag, payload) = tagged.split_first().unwrap();
                    let public = asked.in_public.inner;
                    if wrapped_under != seed.to_be_bytes() {
                        return Ok(refusal(TPM_RC_INTEGRITY_1));
                    }
                    let loaded = match (tag, public.object_type) {
                        (FAKE_TAG_ECC_SIGNING, TpmAlgId::Ecc) => {
                            let Ok(scalar): Result<[u8; 32], _> = payload.try_into() else {
                                return Ok(refusal(TPM_RC_INTEGRITY_1));
                            };
                            if public.unique != TpmuPublicId::Ecc(point_of(&scalar)) {
                                return Ok(refusal(TPM_RC_INTEGRITY_1));
                            }
                            Object::Signing { scalar, public }
                        }
                        (FAKE_TAG_SEALED_DATA, TpmAlgId::KeyedHash) => {
                            if public.unique
                                != TpmuPublicId::KeyedHash(sealed_unique_digest(seed, payload))
                            {
                                return Ok(refusal(TPM_RC_INTEGRITY_1));
                            }
                            Object::Sealed {
                                data: payload.to_vec(),
                                public,
                            }
                        }
                        _ => return Ok(refusal(TPM_RC_INTEGRITY_1)),
                    };
                    let handle = state.load(loaded);
                    answered(
                        &TpmLoadResponse {
                            handles: [TpmHandle::new(handle)],
                            name: TpmBuffer::new(),
                        },
                        authorized,
                    )
                }
                Command::Unseal => {
                    let asked: TpmUnsealCommand = frame.unmarshal().unwrap();
                    assert!(authorized, "the sealed object is authorized");
                    let Some(Object::Sealed { data, public }) =
                        state.object(asked.handles[0].value()).cloned()
                    else {
                        return Ok(refusal(TPM_RC_HANDLE_1));
                    };
                    let disallowed =
                        TpmaObject::SIGN_ENCRYPT | TpmaObject::DECRYPT | TpmaObject::RESTRICTED;
                    if (public.object_attributes.bits() & disallowed.bits()) != 0 {
                        return Ok(refusal(TPM_RC_ATTRIBUTES_1));
                    }
                    let out = state.override_unseal_data.pop_front().unwrap_or(data);
                    answered(
                        &TpmUnsealResponse {
                            handles: [],
                            out_data: TpmBuffer::try_from(out.as_slice()).unwrap(),
                        },
                        authorized,
                    )
                }
                Command::Sign => {
                    let asked: TpmSignCommand = frame.unmarshal().unwrap();
                    assert!(authorized, "the key is authorized");
                    let Some(Object::Signing { scalar, .. }) =
                        state.object(asked.handles[0].value()).cloned()
                    else {
                        return Ok(refusal(TPM_RC_HANDLE_1));
                    };
                    let digest: [u8; 32] = (*asked.digest)
                        .try_into()
                        .expect("a 32-byte SHA-256 digest is signed");
                    assert_eq!(asked.in_scheme.scheme, TpmAlgId::Ecdsa);
                    assert_eq!(asked.validation.tag, TpmSt::HashCheck);
                    assert_eq!(asked.validation.hierarchy, TpmRh::Null);
                    let (r, s) = fake_p256::sign_digest(&scalar, &digest);
                    answered(
                        &TpmSignResponse {
                            handles: [],
                            signature: TpmtSignature {
                                sig_alg: TpmAlgId::Ecdsa,
                                signature: TpmuSignature::Ecdsa(TpmsSignatureEcc {
                                    hash: TpmAlgId::Sha256,
                                    signature_r: TpmBuffer::try_from(r.as_slice()).unwrap(),
                                    signature_s: TpmBuffer::try_from(s.as_slice()).unwrap(),
                                }),
                            },
                        },
                        authorized,
                    )
                }
                Command::FlushContext => {
                    let asked: TpmFlushContextCommand = frame.unmarshal().unwrap();
                    if state
                        .transient
                        .remove(&asked.flush_handle.value())
                        .is_none()
                    {
                        return Ok(refusal(TPM_RC_HANDLE_P1));
                    }
                    answered(&TpmFlushContextResponse::default(), authorized)
                }
                Command::Other(_) => refusal(TPM_RC_COMMAND_CODE),
            })
        }
    }

    impl FakeState {
        fn object(&self, handle: u32) -> Option<&Object> {
            self.transient
                .get(&handle)
                .or_else(|| self.persistent.get(&handle))
        }

        fn load(&mut self, object: Object) -> u32 {
            let handle = self.next_handle;
            self.next_handle += 1;
            self.transient.insert(handle, object);
            handle
        }
    }

    /// `TPM_RC_HANDLE`, of the command's first handle.
    const TPM_RC_HANDLE_1: u32 = 0x18B;
    /// `TPM_RC_HANDLE`, of the command's first parameter.
    const TPM_RC_HANDLE_P1: u32 = 0x1CB;
    /// `TPM_RC_INTEGRITY`, of the command's first parameter.
    const TPM_RC_INTEGRITY_1: u32 = 0x1DF;
    /// `TPM_RC_VALUE`, of the command's first parameter.
    const TPM_RC_VALUE_1: u32 = 0x1C4;
    /// `TPM_RC_ATTRIBUTES`, of the command's first parameter.
    const TPM_RC_ATTRIBUTES_1: u32 = 0x1C2;
    /// `TPM_RC_SCHEME`, of the command's first parameter.
    const TPM_RC_SCHEME_1: u32 = 0x1D2;
    const TPM_RC_COMMAND_CODE: u32 = 0x143;
    const TPM_RC_FAILURE: u32 = 0x101;
    /// The key at the command's first handle is not loaded, as a TPM
    /// restarted since answers.
    const TPM_RC_REFERENCE_H0: u32 = 0x910;
    const TPM_RC_RETRY: u32 = 0x922;
    const TPM_RC_TESTING: u32 = 0x90A;
    const TPM_RC_OBJECT_MEMORY: u32 = 0x902;
    const TPM_RC_LOCKOUT: u32 = 0x921;

    /// A response frame refusing a command with `code`: a bare header.
    fn refusal(code: u32) -> Vec<u8> {
        [
            0x8001_u16.to_be_bytes().as_slice(),
            &10_u32.to_be_bytes(),
            &code.to_be_bytes(),
        ]
        .concat()
    }

    /// A response frame answering with `response`, with a session where
    /// the command was `authorized`.
    fn answered(response: &impl TpmFrame, authorized: bool) -> Vec<u8> {
        let mut frame = vec![0; FRAME_CAPACITY];
        let session = [TpmsAuthResponse::default()];
        let sessions: &[TpmsAuthResponse] = if authorized { &session } else { &[] };
        let mut writer = TpmWriter::new(&mut frame);
        tpm_marshal_response(
            response,
            TpmRc::Fmt0(TpmRcBase::Success),
            sessions,
            &mut writer,
        )
        .unwrap();
        let length = writer.len();
        frame.truncate(length);
        frame
    }

    fn ticket() -> TpmtTkCreation {
        TpmtTkCreation {
            tag: TpmSt::Creation,
            hierarchy: TpmRh::Owner,
            digest: TpmBuffer::new(),
        }
    }

    /// A fresh P-256 key's 32-byte private scalar.
    fn new_key() -> [u8; 32] {
        fake_p256::generate_scalar()
    }

    /// The point of the P-256 key whose private scalar is `scalar`.
    fn point_of(scalar: &[u8; 32]) -> TpmsEccPoint {
        let (x, y) = fake_p256::public_xy(scalar);
        TpmsEccPoint {
            x: TpmBuffer::try_from(x.as_slice()).unwrap(),
            y: TpmBuffer::try_from(y.as_slice()).unwrap(),
        }
    }

    /// A transport to a [`FakeTpm`].
    struct FakeTpmTransport(FakeTpm);

    impl TpmTransport for FakeTpmTransport {
        fn transceive(&mut self, command: &[u8]) -> io::Result<Vec<u8>> {
            self.0.answer(command)
        }

        fn reopen(&mut self) -> io::Result<()> {
            let mut state = self.0.state();
            state.reopens += 1;
            match state.refusing_reopens.pop_front() {
                Some(refusal) => Err(refusal.error()),
                None => Ok(()),
            }
        }
    }

    impl TpmDevice for FakeTpm {
        type Transport = FakeTpmTransport;

        fn open(&self) -> io::Result<FakeTpmTransport> {
            let mut state = self.state();
            state.opens += 1;
            match state.refusing_opens.pop_front() {
                Some(refusal) => Err(refusal.error()),
                None => Ok(FakeTpmTransport(self.clone())),
            }
        }
    }

    fn quick() -> HardwareSigning {
        HardwareSigning {
            sign_timeout: Duration::from_secs(10),
            busy_backoff: Duration::from_millis(1),
        }
    }

    fn store_over(tpm: &FakeTpm) -> LinuxTpmKeyStore<FakeTpm> {
        LinuxTpmKeyStore::new(Arc::new(tpm.clone()), quick())
    }

    /// Asserts that `signature` is `public_key`'s ECDSA P-256 SHA-256
    /// signature of `message`, verified directly by `ring`.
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

    fn parent_of_ref(key_ref: &HardwareKeyRef) -> LinuxTpmParentSrk {
        let HardwareKeyRef::LinuxTpm { parent_srk, .. } = key_ref else {
            panic!("a Linux TPM key ref: {key_ref:?}");
        };
        *parent_srk
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// A storage key at `0x81000001` of the machine's tools: the TCG's ECC
    /// P-256 one, as `tpm2_createprimary` and `systemd` make it.
    fn persistent_ecc_srk() -> TpmtPublic {
        srk_template()
    }

    /// The RSA-2048 storage key the TCG's other template makes, as older
    /// tools keep at `0x81000001`.
    fn persistent_rsa_srk(key_bits: u16) -> TpmtPublic {
        TpmtPublic {
            object_type: TpmAlgId::Rsa,
            parameters: TpmuPublicParms::Rsa(TpmsRsaParms {
                symmetric: TpmtSymDef {
                    algorithm: TpmAlgId::Aes,
                    key_bits: TpmuSymKeyBits::Aes(TpmUint16::new(128)),
                    mode: TpmuSymMode::Aes(TpmAlgId::Cfb),
                },
                scheme: TpmtRsaScheme::default(),
                key_bits: TpmUint16::new(key_bits),
                exponent: Default::default(),
            }),
            unique: TpmuPublicId::Rsa(TpmBuffer::new()),
            ..srk_template()
        }
    }

    /// A probe opens the device and closes it again, sending the TPM
    /// nothing: a device refused to this user is for its user to put right,
    /// one not there, or with no TPM behind it (`ENODEV`, `ENXIO`), is no
    /// TPM to keep a key in, and one failing to open otherwise may open
    /// shortly, so is no reason to keep a key in software.
    #[test]
    fn a_probe_opens_the_device_and_asks_the_tpm_nothing() {
        let tpm = FakeTpm::new();
        let store = store_over(&tpm);
        assert_eq!(store.probe(), HardwareProbe::Available);

        tpm.refuse_open(Refusal::Kind(io::ErrorKind::PermissionDenied));
        assert_eq!(
            store.probe(),
            HardwareProbe::FixableBlock(HardwareCause::LinuxTpmPermissionDenied)
        );
        tpm.refuse_open(Refusal::Kind(io::ErrorKind::NotFound));
        let HardwareProbe::Unavailable(HardwareCause::NoHardware(detail)) = store.probe() else {
            panic!("no device is no TPM");
        };
        assert_eq!(detail, "there is no /dev/tpmrm0");
        for errno in [ENODEV, ENXIO] {
            tpm.refuse_open(Refusal::Errno(errno));
            let HardwareProbe::Unavailable(HardwareCause::NoHardware(detail)) = store.probe()
            else {
                panic!("a device with no TPM behind it is no TPM");
            };
            assert!(
                detail.starts_with("/dev/tpmrm0 has no TPM behind it"),
                "{detail}"
            );
        }
        for refusal in [
            Refusal::Kind(io::ErrorKind::Other),
            Refusal::Kind(io::ErrorKind::Interrupted),
        ] {
            tpm.refuse_open(refusal);
            let HardwareProbe::Transient(detail) = store.probe() else {
                panic!("a device that does not open now may open shortly: {refusal:?}");
            };
            assert!(
                detail.contains("/dev/tpmrm0 could not be opened"),
                "{detail}"
            );
        }
        tpm.refuse_open(Refusal::Kind(io::ErrorKind::Other));
        assert!(matches!(
            store.create("label").err().unwrap(),
            HardwareError::Transient(_)
        ));

        assert_eq!(tpm.state().opens, 8);
        assert!(tpm.sent().is_empty(), "nothing is asked of the TPM");
    }

    /// Where no storage key is kept at `0x81000001`, a key is made under
    /// the one the TCG's template derives, which is flushed once the key is
    /// loaded; the key signs as it should, opens again from what the marker
    /// keeps of it alone, and is unloaded once nothing signs with it.
    /// Nothing is ever made to persist in the TPM.
    #[test]
    fn a_key_is_made_under_a_derived_srk_where_none_persists() {
        let tpm = FakeTpm::new();
        let store = store_over(&tpm);
        let (key_ref, signer) = store.create("label").unwrap();
        assert_eq!(
            parent_of_ref(&key_ref),
            LinuxTpmParentSrk::TransientOwnerEccP256
        );
        assert_eq!(
            tpm.sent(),
            [
                Command::ReadPublic,
                Command::CreatePrimary,
                Command::Create,
                Command::Load,
                Command::FlushContext,
            ]
        );
        assert_eq!(tpm.loaded(), 1, "the key alone, its storage key flushed");
        let public_key = signer.public_key().to_vec();
        assert_eq!(public_key.len(), 91);
        assert_fake_signed(&public_key, b"message", &signer.sign(b"message").unwrap());
        drop(signer);
        assert_eq!(tpm.loaded(), 0, "the key is unloaded");

        let opened = store.open(&key_ref).unwrap();
        assert_eq!(opened.public_key(), public_key);
        assert_fake_signed(&public_key, b"again", &opened.sign(b"again").unwrap());
        crate::pairing::IdentityMaterial::minted(opened).unwrap();
        assert_eq!(tpm.loaded(), 0);
        assert_eq!(
            tpm.calls(Command::CreatePrimary),
            2,
            "derived again to open"
        );

        store.delete(&key_ref).unwrap();
        assert!(
            tpm.sent()
                .iter()
                .all(|command| !matches!(command, Command::Other(_))),
            "nothing else, TPM2_EvictControl least of all, is sent: {:?}",
            tpm.sent()
        );
    }

    /// The storage key is the TCG's ECC P-256 one, its template frozen as
    /// TCG TPM v2.0 Provisioning Guidance §7.5.1 writes it, and the key an
    /// unrestricted ECDSA P-256 signing key over SHA-256; every command
    /// touching a key, or the owner hierarchy, is authorized.
    #[test]
    fn the_templates_are_the_tcgs_and_an_ecdsa_signing_keys() {
        let tpm = FakeTpm::new();
        let (_, signer) = store_over(&tpm).create("label").unwrap();
        signer.sign(b"message").unwrap();
        let [srk] = tpm.templates(Command::CreatePrimary).try_into().unwrap();
        // Type ECC, name SHA-256, attributes, no policy, AES-128-CFB, no
        // scheme, NIST P-256, no KDF, and an empty point.
        assert_eq!(
            hex(&marshalled(&srk)),
            concat!(
                "0023", "000b", "00030472", "0000", "0006", "0080", "0043", "0010", "0003", "0010",
                "0000", "0000",
            )
        );
        let [key] = tpm.templates(Command::Create).try_into().unwrap();
        // Type ECC, name SHA-256, attributes, no policy, no symmetric
        // algorithm, ECDSA over SHA-256, NIST P-256, no KDF, and an empty
        // point.
        assert_eq!(
            hex(&marshalled(&key)),
            concat!(
                "0023", "000b", "00040472", "0000", "0010", "0018", "000b", "0003", "0010", "0000",
                "0000",
            )
        );
        for (command, authorized) in tpm.state().calls.clone() {
            let expected = matches!(
                command,
                Command::CreatePrimary | Command::Create | Command::Load | Command::Sign
            );
            assert_eq!(authorized, expected, "{command:?}");
        }
    }

    /// A storage key the machine's tools keep at `0x81000001`, of either
    /// kind they keep, is the one a key is made under, and none is derived;
    /// a key there of any other kind is passed over for a derived one.
    #[test]
    fn a_persistent_srk_is_used_only_where_it_is_a_storage_key() {
        for (persistent, used) in [
            (persistent_ecc_srk(), true),
            (persistent_rsa_srk(2048), true),
            (persistent_rsa_srk(1024), false),
            (key_template(), false),
            (
                TpmtPublic {
                    object_attributes: TpmaObject::from_bits_truncate(
                        SRK_ATTRIBUTES & !TpmaObject::FIXED_TPM.bits(),
                    ),
                    ..srk_template()
                },
                false,
            ),
            (
                TpmtPublic {
                    parameters: TpmuPublicParms::Ecc(TpmsEccParms {
                        curve_id: TpmEccCurve::NistP384,
                        ..match srk_template().parameters {
                            TpmuPublicParms::Ecc(ecc) => ecc,
                            _ => unreachable!(),
                        }
                    }),
                    ..srk_template()
                },
                false,
            ),
        ] {
            let tpm = FakeTpm::new();
            tpm.persist(persistent.clone());
            let store = store_over(&tpm);
            let (key_ref, signer) = store.create("label").unwrap();
            let expected = if used {
                LinuxTpmParentSrk::Persistent0x81000001
            } else {
                LinuxTpmParentSrk::TransientOwnerEccP256
            };
            assert_eq!(parent_of_ref(&key_ref), expected, "{persistent:?}");
            assert_eq!(
                tpm.calls(Command::CreatePrimary),
                usize::from(!used),
                "{persistent:?}"
            );
            signer.sign(b"message").unwrap();
            drop(signer);
            store.open(&key_ref).unwrap().sign(b"again").unwrap();
            assert_eq!(tpm.loaded(), 0);
        }
    }

    /// A key made under the storage key at `0x81000001` is refused for good
    /// once that key is gone, or replaced by one that is no storage key; one
    /// replaced by another storage key refuses the key's blob as the TPM
    /// does. Only a key made under `0x81000001` asks for it.
    #[test]
    fn a_key_whose_persistent_srk_is_gone_or_replaced_is_refused_for_good() {
        let tpm = FakeTpm::new();
        tpm.persist(persistent_ecc_srk());
        let store = store_over(&tpm);
        let (key_ref, signer) = store.create("label").unwrap();
        drop(signer);

        tpm.unpersist();
        assert!(matches!(
            store.open(&key_ref).err().unwrap(),
            HardwareError::PermanentRefusal(PermanentLossReason::LinuxPersistentSrkMismatch)
        ));
        tpm.persist(key_template());
        assert!(matches!(
            store.open(&key_ref).err().unwrap(),
            HardwareError::PermanentRefusal(PermanentLossReason::LinuxPersistentSrkMismatch)
        ));
        tpm.persist(persistent_ecc_srk());
        assert!(matches!(
            store.open(&key_ref).err().unwrap(),
            HardwareError::PermanentRefusal(PermanentLossReason::LinuxTpmIntegrity)
        ));
        assert_eq!(tpm.calls(Command::CreatePrimary), 0);
        assert_eq!(tpm.loaded(), 0);
    }

    /// A key a TPM since cleared, or another TPM, wrapped is refused for
    /// good (`TPM_RC_INTEGRITY`, `TPM_RC_VALUE`), as is a marker whose
    /// blobs are no TPM's; a key of another platform's hardware is refused
    /// for good, and deleting one of this platform's asks the TPM nothing.
    #[test]
    fn a_key_the_tpm_refuses_is_lost_for_good() {
        let tpm = FakeTpm::new();
        let store = store_over(&tpm);
        let (key_ref, signer) = store.create("label").unwrap();
        drop(signer);

        tpm.clear();
        assert!(matches!(
            store.open(&key_ref).err().unwrap(),
            HardwareError::PermanentRefusal(PermanentLossReason::LinuxTpmIntegrity)
        ));
        let (key_ref, signer) = store.create("label").unwrap();
        drop(signer);
        tpm.fail_next(Command::Load, Fault::Code(TPM_RC_VALUE_1));
        assert!(matches!(
            store.open(&key_ref).err().unwrap(),
            HardwareError::PermanentRefusal(PermanentLossReason::LinuxTpmIntegrity)
        ));
        assert_eq!(
            tpm.loaded(),
            0,
            "the derived storage key is flushed all the same"
        );

        let HardwareKeyRef::LinuxTpm { public_blob, .. } = key_ref.clone() else {
            unreachable!()
        };
        for (private_blob, public_blob) in [
            (vec![0, 5, 1], public_blob.clone()),
            (Vec::new(), public_blob),
            (vec![0, 0], vec![0, 2, 0, 0]),
        ] {
            let sent = tpm.sent().len();
            let mangled = HardwareKeyRef::LinuxTpm {
                parent_srk: LinuxTpmParentSrk::TransientOwnerEccP256,
                private_blob,
                public_blob,
            };
            assert!(matches!(
                store.open(&mangled).err().unwrap(),
                HardwareError::PermanentRefusal(PermanentLossReason::LinuxTpmIntegrity)
            ));
            assert_eq!(tpm.sent().len(), sent, "nothing is asked of the TPM");
        }

        let sent = tpm.sent().len();
        store.delete(&key_ref).unwrap();
        for foreign in [
            HardwareKeyRef::MacosSecureEnclave {
                item: crate::secret_store::ItemId::random(),
            },
            HardwareKeyRef::WindowsTpm {
                item: crate::secret_store::ItemId::random(),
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
        assert_eq!(tpm.sent().len(), sent, "nothing is asked of the TPM");
    }

    /// A busy TPM (`TPM_RC_RETRY`, `TPM_RC_TESTING`, `TPM_RC_OBJECT_MEMORY`)
    /// is asked again a few times, whether it is signing or making or
    /// opening a key, before it fails as busy; a locked-out one fails at
    /// once, for its user to put right.
    #[test]
    fn a_busy_tpm_is_asked_again_a_few_times() {
        let tpm = FakeTpm::new();
        let store = store_over(&tpm);
        tpm.fail_next(Command::CreatePrimary, Fault::Code(TPM_RC_RETRY));
        tpm.fail_next(Command::CreatePrimary, Fault::Code(TPM_RC_OBJECT_MEMORY));
        tpm.fail_next(Command::ReadPublic, Fault::Code(TPM_RC_TESTING));
        tpm.fail_next(Command::ReadPublic, Fault::Code(TPM_RC_TESTING));
        tpm.fail_next(Command::Create, Fault::Code(TPM_RC_OBJECT_MEMORY));
        tpm.fail_next(Command::Load, Fault::Code(TPM_RC_RETRY));
        let (key_ref, signer) = store
            .create("label")
            .expect("each busy answer is asked again");
        assert_eq!(tpm.calls(Command::ReadPublic), 3);
        assert_eq!(
            tpm.calls(Command::CreatePrimary),
            3,
            "the last of three answered"
        );

        tpm.fail_next(Command::Sign, Fault::Code(TPM_RC_RETRY));
        tpm.fail_next(Command::Sign, Fault::Code(TPM_RC_TESTING));
        signer.sign(b"message").unwrap();
        assert_eq!(tpm.calls(Command::Sign), 3);

        for code in [TPM_RC_RETRY, TPM_RC_OBJECT_MEMORY, TPM_RC_TESTING] {
            tpm.fail_next(Command::Sign, Fault::Code(code));
        }
        assert!(matches!(
            refused(&signer.sign(b"message").unwrap_err()),
            HardwareError::FixableBlock(HardwareCause::TpmBusy)
        ));
        assert_eq!(tpm.calls(Command::Sign), 6, "three attempts");
        drop(signer);

        for _ in 0..3 {
            tpm.fail_next(Command::Load, Fault::Code(TPM_RC_RETRY));
        }
        assert!(matches!(
            store.open(&key_ref).err().unwrap(),
            HardwareError::FixableBlock(HardwareCause::TpmBusy)
        ));
        tpm.fail_next(Command::Load, Fault::Code(TPM_RC_LOCKOUT));
        assert!(matches!(
            store.open(&key_ref).err().unwrap(),
            HardwareError::FixableBlock(HardwareCause::TpmLockout)
        ));
        assert_eq!(tpm.state().reopens, 0, "a busy TPM is not reopened");
        assert_eq!(tpm.loaded(), 0);
    }

    /// A key the TPM no longer has loaded (`TPM_RC_HANDLE`,
    /// `TPM_RC_REFERENCE_H0`), or whose device failed under it (`EIO`,
    /// `ENODEV`), as after the machine slept, is loaded again once, the
    /// device reopened, within the signature; lost again at once, the
    /// signature fails and may pass, and the next is asked afresh. Any other
    /// failure of the device is not healed so.
    #[test]
    fn a_lost_key_is_loaded_again_once() {
        let tpm = FakeTpm::new();
        let store = store_over(&tpm);
        let (_, signer) = store.create("label").unwrap();
        let public_key = signer.public_key().to_vec();

        tpm.invalidate_handles();
        assert_fake_signed(&public_key, b"message", &signer.sign(b"message").unwrap());
        assert_eq!(tpm.state().reopens, 1);
        assert_eq!(tpm.calls(Command::Load), 2, "loaded again once");
        assert_eq!(tpm.loaded(), 1, "the key alone");

        for errno in [EIO, ENODEV] {
            tpm.fail_next(Command::Sign, Fault::Errno(errno));
            assert_fake_signed(&public_key, b"message", &signer.sign(b"message").unwrap());
        }
        assert_eq!(tpm.state().reopens, 3);
        assert_eq!(tpm.loaded(), 1, "each key loaded before is unloaded");

        tpm.fail_next(Command::Sign, Fault::Code(TPM_RC_REFERENCE_H0));
        assert_fake_signed(&public_key, b"message", &signer.sign(b"message").unwrap());
        assert_eq!(tpm.state().reopens, 4);

        tpm.fail_next(Command::Sign, Fault::Code(TPM_RC_HANDLE_1));
        tpm.fail_next(Command::Sign, Fault::Errno(EIO));
        assert!(matches!(
            refused(&signer.sign(b"message").unwrap_err()),
            HardwareError::Transient(_)
        ));
        assert_eq!(tpm.state().reopens, 5, "once a signature");
        signer.sign(b"message").unwrap();

        // `EPIPE`: nothing a reload heals.
        tpm.fail_next(Command::Sign, Fault::Errno(32));
        assert!(matches!(
            refused(&signer.sign(b"message").unwrap_err()),
            HardwareError::Transient(_)
        ));
        assert_eq!(tpm.state().reopens, 5);
        drop(signer);
        assert_eq!(tpm.loaded(), 0);
    }

    /// A key the TPM was cleared under while it was loaded fails to load
    /// again for good, and is never asked again; nor is one whose
    /// persistent storage key went with it.
    #[test]
    fn a_key_refused_for_good_on_its_reload_is_never_asked_again() {
        for persistent in [false, true] {
            let tpm = FakeTpm::new();
            if persistent {
                tpm.persist(persistent_ecc_srk());
            }
            let (_, signer) = store_over(&tpm).create("label").unwrap();
            tpm.clear();
            let error = signer.sign(b"message").unwrap_err();
            let expected = if persistent {
                PermanentLossReason::LinuxPersistentSrkMismatch
            } else {
                PermanentLossReason::LinuxTpmIntegrity
            };
            let HardwareError::PermanentRefusal(reason) = refused(&error) else {
                panic!("refused for good: {error:#}");
            };
            assert_eq!(*reason, expected);
            assert_eq!(tpm.state().reopens, 1, "reopened once, and not again");
            assert_eq!(tpm.calls(Command::Sign), 1);
        }
    }

    /// The TPM's answers are told apart by kind: a key's blob the TPM
    /// refuses is lost for good only where it was what was loaded; a
    /// locked-out TPM is for its user to put right; a busy one stayed busy
    /// only once asked again; and anything else may pass.
    #[test]
    fn every_response_code_is_told_apart_by_kind() {
        let answered = |code| TpmFailure::Answered(ResponseCode(code));
        for code in [
            TPM_RC_INTEGRITY_1,
            0x9F,
            TPM_RC_VALUE_1,
            0x84,
            0x10B, // TPM_RC_PRIVATE
            0x155, // TPM_RC_SENSITIVE
            0x1D5, // TPM_RC_SIZE (parameter 1)
        ] {
            for saved_doing in [Doing::LoadKey, Doing::LoadSealedSeed, Doing::UnsealSeed] {
                assert!(
                    matches!(
                        hardware_error(answered(code), saved_doing),
                        HardwareError::PermanentRefusal(PermanentLossReason::LinuxTpmIntegrity)
                    ),
                    "{code:#x} to {saved_doing:?}"
                );
            }
            for doing in [
                Doing::ReadSrk,
                Doing::DeriveSrk,
                Doing::MakeKey,
                Doing::SealSeed,
                Doing::LoadNewKey,
                Doing::LoadNewSealedSeed,
                Doing::UnsealNewSeed,
                Doing::Sign,
            ] {
                assert!(
                    matches!(
                        hardware_error(answered(code), doing),
                        HardwareError::Transient(_)
                    ),
                    "{code:#x} to {doing:?}"
                );
            }
        }
        assert!(matches!(
            hardware_error(answered(TPM_RC_LOCKOUT), Doing::Sign),
            HardwareError::FixableBlock(HardwareCause::TpmLockout)
        ));
        for code in [TPM_RC_RETRY, TPM_RC_TESTING, TPM_RC_OBJECT_MEMORY] {
            assert!(matches!(
                hardware_error(answered(code), Doing::MakeKey),
                HardwareError::FixableBlock(HardwareCause::TpmBusy)
            ));
            assert!(matches!(
                handle_failure(answered(code)),
                HandleFailure::Busy(_)
            ));
        }
        for lost in [
            answered(TPM_RC_HANDLE_1),
            answered(0x8B),
            answered(TPM_RC_REFERENCE_H0),
            TpmFailure::Io(io::Error::from_raw_os_error(EIO)),
            TpmFailure::Io(io::Error::from_raw_os_error(ENODEV)),
            TpmFailure::Io(io::Error::from_raw_os_error(ENOENT)),
            TpmFailure::Io(io::Error::from_raw_os_error(EINVAL)),
            TpmFailure::Io(io::Error::from_raw_os_error(EFAULT)),
        ] {
            assert!(matches!(handle_failure(lost), HandleFailure::HandleLost(_)));
        }
        assert_eq!(
            hardware_error(answered(0x1C2), Doing::MakeKey).to_string(),
            "the TPM 2.0 could not make a key: it answered TPM_RC_ATTRIBUTES (0x1c2)"
        );
        assert_eq!(
            hardware_error(answered(0x0B0F_0000), Doing::Sign).to_string(),
            "the TPM 2.0 could not sign: it answered 0x0b0f0000"
        );
    }

    /// Through the kernel's resource manager, as `/dev/tpmrm0` is, a key
    /// whose context the manager lost, as after the machine slept, fails
    /// the signature's write (`EINVAL` for a handle it no longer maps;
    /// `ENOENT`, `EINVAL` or `EFAULT` for a context that will not load
    /// again after a TPM reset): the key is loaded again once, the device
    /// reopened, within the signature.
    #[test]
    fn a_key_the_resource_manager_lost_is_loaded_again() {
        let tpm = FakeTpm::new();
        tpm.behind_a_resource_manager();
        let store = store_over(&tpm);
        let (_, signer) = store.create("label").unwrap();
        let public_key = signer.public_key().to_vec();

        tpm.invalidate_handles();
        assert_fake_signed(&public_key, b"message", &signer.sign(b"message").unwrap());
        assert_eq!(tpm.state().reopens, 1);
        assert_eq!(
            tpm.calls(Command::Sign),
            1,
            "the failed write reached no TPM"
        );

        for errno in [ENOENT, EINVAL, EFAULT] {
            tpm.fail_next(Command::Sign, Fault::Errno(errno));
            assert_fake_signed(&public_key, b"message", &signer.sign(b"message").unwrap());
        }
        assert_eq!(tpm.state().reopens, 4);
        drop(signer);
        assert_eq!(tpm.loaded(), 0);
    }

    /// A key whose reload fails, its device not reopening or the key not
    /// loading, is left unloaded rather than named by a handle that names
    /// nothing, or another's object: the next signature loads it first,
    /// never sending a signature or a flush to the stale handle.
    #[test]
    fn a_key_whose_reload_fails_is_loaded_by_the_next_signature() {
        for failing in ["reopen", "load"] {
            let tpm = FakeTpm::new();
            let store = store_over(&tpm);
            let (_, signer) = store.create("label").unwrap();
            let public_key = signer.public_key().to_vec();

            tpm.invalidate_handles();
            match failing {
                "reopen" => tpm.refuse_reopen(Refusal::Kind(io::ErrorKind::Other)),
                _ => tpm.fail_next(Command::Load, Fault::Code(TPM_RC_FAILURE)),
            }
            assert!(
                matches!(
                    refused(&signer.sign(b"message").unwrap_err()),
                    HardwareError::Transient(_)
                ),
                "{failing}"
            );

            let sent = tpm.sent().len();
            assert_fake_signed(&public_key, b"again", &signer.sign(b"again").unwrap());
            assert_eq!(
                tpm.sent()[sent..],
                [
                    Command::CreatePrimary,
                    Command::Load,
                    Command::FlushContext,
                    Command::Sign,
                ],
                "{failing}"
            );
            drop(signer);
            assert_eq!(tpm.loaded(), 0, "{failing}");
        }
    }

    /// A key the TPM made but would not load at once was never recorded,
    /// so is no key lost: making it fails as may pass, and nothing of it
    /// is left loaded.
    #[test]
    fn a_key_just_made_that_will_not_load_is_no_key_lost() {
        let tpm = FakeTpm::new();
        let store = store_over(&tpm);
        for code in [TPM_RC_INTEGRITY_1, TPM_RC_VALUE_1] {
            tpm.fail_next(Command::Load, Fault::Code(code));
            assert!(matches!(
                store.create("label").err().unwrap(),
                HardwareError::Transient(_)
            ));
            assert_eq!(tpm.loaded(), 0);
        }
        store.create("label").unwrap();
    }

    /// A reader handing a frame over in pieces of its own choosing.
    struct Pieces(VecDeque<Vec<u8>>);

    impl Read for Pieces {
        fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
            let Some(mut piece) = self.0.pop_front() else {
                return Ok(0);
            };
            let taken = piece.len().min(into.len());
            into[..taken].copy_from_slice(&piece[..taken]);
            if taken < piece.len() {
                self.0.push_front(piece.split_off(taken));
            }
            Ok(taken)
        }
    }

    /// A response frame is read whole, however many reads it comes in, and
    /// no further than its header says; one that ends early, or whose
    /// header says it is shorter than a header or longer than a TPM's
    /// buffer, is refused.
    #[test]
    fn a_frame_is_read_whole_however_it_arrives() {
        let mut frame = refusal(0);
        frame[5] = 14;
        frame.extend([1, 2, 3, 4]);
        let whole = frame.clone();
        let trailing = [whole.as_slice(), &[9, 9]].concat();
        for pieces in [
            vec![whole.clone()],
            vec![
                whole[..3].to_vec(),
                whole[3..11].to_vec(),
                whole[11..].to_vec(),
            ],
            whole.iter().map(|byte| vec![*byte]).collect(),
            vec![trailing],
        ] {
            assert_eq!(read_frame(&mut Pieces(pieces.into())).unwrap(), whole);
        }

        let short = read_frame(&mut Pieces(vec![whole[..12].to_vec()].into())).unwrap_err();
        assert_eq!(short.kind(), io::ErrorKind::UnexpectedEof);
        for size in [9_u32, 4097] {
            let mut header = refusal(0);
            header[2..6].copy_from_slice(&size.to_be_bytes());
            let refused = read_frame(&mut Pieces(vec![header].into())).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidData, "{size}");
        }
    }

    // -----------------------------------------------------------------------
    // Post-quantum LinuxIdentityBackend tests (#1136) — deterministic,
    // cross-platform fake transport covering hybrid TPM+sealed seed and
    // standalone Secret Service / consented file ML-DSA-87.
    // -----------------------------------------------------------------------

    struct CountingSecretStore {
        inner: Arc<dyn SecretStore>,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl CountingSecretStore {
        fn wrap(inner: Arc<dyn SecretStore>) -> Self {
            Self {
                inner,
                calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl SecretStore for CountingSecretStore {
        fn put(&self, item: &ItemId, label: &str, bytes: &[u8]) -> Result<(), StoreUnavailable> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.put(item, label, bytes)
        }

        fn get(&self, item: &ItemId) -> Result<Stored, StoreUnavailable> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.get(item)
        }

        fn delete(&self, item: &ItemId) -> Result<(), StoreUnavailable> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.delete(item)
        }
    }

    struct ErrorSecretStore(Box<dyn Fn() -> anyhow::Error + Send + Sync>);

    impl ErrorSecretStore {
        fn plain(message: impl Into<String>) -> Self {
            let message = message.into();
            Self(Box::new(move || anyhow!("{message}")))
        }

        fn nested(outer: impl Into<String>, inner: impl Into<String>) -> Self {
            let outer = outer.into();
            let inner = inner.into();
            Self(Box::new(move || anyhow!("{inner}").context(outer.clone())))
        }
    }

    impl SecretStore for ErrorSecretStore {
        fn put(&self, _item: &ItemId, _label: &str, _bytes: &[u8]) -> Result<(), StoreUnavailable> {
            Err((self.0)().into())
        }

        fn get(&self, _item: &ItemId) -> Result<Stored, StoreUnavailable> {
            Err((self.0)().into())
        }

        fn delete(&self, _item: &ItemId) -> Result<(), StoreUnavailable> {
            Err((self.0)().into())
        }
    }

    struct SteppingClock {
        step: Duration,
        now: Mutex<Duration>,
    }

    impl SteppingClock {
        fn new(step: Duration) -> Self {
            Self {
                step,
                now: Mutex::new(Duration::ZERO),
            }
        }
    }

    impl Clock for SteppingClock {
        fn now(&self) -> Duration {
            let mut guard = self.now.lock().unwrap();
            let current = *guard;
            *guard += self.step;
            current
        }
    }

    fn linux_backend(
        tpm: &FakeTpm,
        secret_store: Arc<dyn SecretStore>,
        in_wsl: bool,
    ) -> Arc<LinuxIdentityBackend<FakeTpm>> {
        Arc::new(LinuxIdentityBackend::new(
            Arc::new(tpm.clone()),
            quick(),
            secret_store,
            in_wsl,
        ))
    }

    fn linux_custody(dir: &std::path::Path, backend: Arc<dyn IdentityBackend>) -> IdentityCustody {
        IdentityCustody::new(IdentityCustodyConfig::new(
            dir.to_path_buf(),
            "test",
            true,
            backend,
        ))
    }

    fn release_unattended_controls() -> IdentityControls {
        IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: None,
            software_store: None,
            interaction: InteractionMode::Unattended,
        }
    }

    /// Asserts that `signer` produces a valid RFC 10073 composite signature for
    /// `message` AND that tampering with either the ML-DSA-65 prefix or the
    /// ECDSA P-256 DER tail causes verification to fail — proving both halves.
    fn assert_both_hybrid_components_verified(signer: &PqIdentitySigner, message: &[u8]) {
        assert_eq!(signer.kind(), IdentityKind::HybridMlDsa65EcdsaP256Sha512);
        let sig = signer.sign(message).expect("hybrid signing succeeds");
        signer
            .identity()
            .verify(message, &sig)
            .expect("valid composite signature verifies");

        // Corrupt 1 bit in the ML-DSA-65 half (bytes 0..3309).
        let mut bad_mldsa = sig.clone();
        bad_mldsa[0] ^= 0x01;
        assert!(
            signer.identity().verify(message, &bad_mldsa).is_err(),
            "corrupted ML-DSA-65 half must fail verification"
        );

        // Corrupt 1 bit in the ECDSA P-256 DER tail (last byte of s).
        let mut bad_ecdsa = sig;
        let last = bad_ecdsa.len() - 1;
        bad_ecdsa[last] ^= 0x01;
        assert!(
            signer.identity().verify(message, &bad_ecdsa).is_err(),
            "corrupted ECDSA P-256 half must fail verification"
        );
    }

    /// The sealed seed template's wire bytes match TCG TPM 2.0 sealed keyed-hash
    /// rules, every real TPM command sent during hybrid create/open/sign/flush
    /// stays strictly within the 4096-byte kernel frame bound, oversized load
    /// blobs fail closed before touching the TPM, and malformed/oversized
    /// response frames are rejected.
    #[test]
    fn linux_hybrid_templates_and_actual_tpm_command_frame_bounds() {
        // KeyedHash (0008), SHA-256 name (000b), fixedTPM|fixedParent|userWithAuth|noDA (00000452),
        // empty authPolicy (0000), TPM_ALG_NULL scheme (0010), empty unique digest (0000).
        assert_eq!(
            hex(&marshalled(&sealed_data_template())),
            concat!("0008", "000b", "00000452", "0000", "0010", "0000")
        );

        // Direct Zeroizing marshaller for TPM2_Create sealing must match
        // `tpm_marshal_command(&TpmCreateCommand { ... })` byte for byte.
        let sample_seed = [0xA5u8; ML_DSA_SEED_LEN];
        let (direct_frame, direct_len) =
            Tpm::<FakeTpmTransport>::marshal_seal_seed_frame(PERSISTENT_SRK, &sample_seed).unwrap();
        let mut expected_frame = vec![0u8; FRAME_CAPACITY];
        let expected_len = {
            let mut writer = TpmWriter::new(&mut expected_frame);
            let reference_cmd = TpmCreateCommand {
                handles: [TpmHandle::new(PERSISTENT_SRK)],
                in_sensitive: Tpm2bSensitiveCreate {
                    inner: TpmsSensitiveCreate {
                        user_auth: TpmBuffer::new(),
                        data: TpmBuffer::try_from(sample_seed.as_slice()).unwrap(),
                    },
                },
                in_public: Tpm2bPublic {
                    inner: sealed_data_template(),
                },
                outside_info: TpmBuffer::new(),
                creation_pcr: Default::default(),
            };
            tpm_marshal_command(&reference_cmd, TpmSt::Sessions, &[password()], &mut writer)
                .unwrap();
            writer.len()
        };
        assert_eq!(&direct_frame[..direct_len], &expected_frame[..expected_len]);

        let tpm = FakeTpm::new();
        let backend = linux_backend(&tpm, Arc::new(NoSecretStore), false);
        let created = backend
            .create(BackendCreateTarget::Hybrid, "test")
            .expect("hybrid creation succeeds");
        assert_both_hybrid_components_verified(&created.signer, b"frame-bounds-check");
        drop(created.signer);

        let reopened = backend
            .open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &created.storage)
            .expect("hybrid open succeeds");
        assert_both_hybrid_components_verified(&reopened, b"after-reopen");
        drop(reopened);

        // Every actual command sent across create, load, unseal, sign, and flush
        // must fit strictly inside HEADER..=FRAME_CAPACITY.
        let lengths = tpm.state().command_lengths.clone();
        assert!(!lengths.is_empty());
        for (cmd, len) in &lengths {
            assert!(
                (HEADER..=FRAME_CAPACITY).contains(len),
                "{cmd:?} frame length {len} outside {HEADER}..={FRAME_CAPACITY}"
            );
            assert!(
                !matches!(cmd, Command::Other(_)),
                "unexpected TPM command sent: {cmd:?}"
            );
        }
        // Check that all expected command kinds were actually exercised.
        for expected in [
            Command::ReadPublic,
            Command::CreatePrimary,
            Command::Create,
            Command::Load,
            Command::Unseal,
            Command::Sign,
            Command::FlushContext,
        ] {
            assert!(
                lengths.iter().any(|(cmd, _)| *cmd == expected),
                "expected {expected:?} in command log"
            );
        }

        // Check checked_command_frame_len explicitly on oversized synthetic load blobs:
        // constructing blobs whose combined TPM2_Load frame exceeds 4096 bytes must fail
        // closed locally before touching the TPM.
        let StorageReference::LinuxHybrid {
            parent_srk,
            p256_private_blob,
            p256_public_blob,
            ml_dsa_65_sealed_public_blob,
            ..
        } = created.storage.clone()
        else {
            panic!("expected LinuxHybrid");
        };
        let mut huge_private = Vec::with_capacity(2 + 4090);
        huge_private.extend_from_slice(&(4090u16).to_be_bytes());
        huge_private.resize(2 + 4090, 0xAA);
        let oversized = StorageReference::LinuxHybrid {
            parent_srk,
            p256_private_blob,
            p256_public_blob,
            ml_dsa_65_sealed_private_blob: huge_private,
            ml_dsa_65_sealed_public_blob,
        };
        let calls_before = tpm.sent().len();
        let err = backend
            .open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &oversized)
            .unwrap_err();
        assert!(matches!(
            err,
            BackendError::Permanent {
                cause: PermanentLossCause::CorruptMaterial,
                ..
            }
        ));
        assert_eq!(
            tpm.sent().len(),
            calls_before,
            "oversized blob must fail before touching the TPM"
        );

        // Malformed response frames (>4096, size mismatch, trailing bytes on error)
        // must be rejected cleanly as Transient / Blocked, never panicking or misclassifying.
        for bad_frame in [
            vec![0u8; FRAME_CAPACITY + 1],
            {
                let mut f = refusal(0);
                f[2..6].copy_from_slice(&999u32.to_be_bytes());
                f
            },
            {
                let mut f = refusal(TPM_RC_FAILURE);
                f.extend_from_slice(&[0xDE, 0xAD]);
                let len = u32::try_from(f.len()).unwrap();
                f[2..6].copy_from_slice(&len.to_be_bytes());
                f
            },
        ] {
            tpm.override_next_raw_response(bad_frame);
            let err = backend
                .open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &created.storage)
                .unwrap_err();
            assert!(
                matches!(
                    err,
                    BackendError::Blocked {
                        cause: CustodyBlockCause::Transient,
                        ..
                    }
                ),
                "malformed TPM response must fail as transient block, got {err:?}"
            );
        }
        assert_eq!(tpm.loaded(), 0);
    }

    /// Linux hybrid custody works end-to-end under both transient derived SRK
    /// and persistent SRK at `0x81000001` (ECC P-256 and RSA-2048, while
    /// passing over non-storage persistent keys): wraps both halves under the
    /// exact same parent inline in `server-identity.json`, unseals ONCE per
    /// load across repeated signatures, proves both hybrid components after
    /// restart, leaks zero handles, and never mutates persistent TPM slots or
    /// depends on native TPM ML-DSA.
    #[test]
    fn linux_hybrid_transient_and_persistent_parent_round_trip_and_unseal_once() {
        for (label, persistent, expected_srk) in [
            (
                "transient_no_persistent",
                None,
                LinuxTpmParentSrk::TransientOwnerEccP256,
            ),
            (
                "persistent_ecc_srk",
                Some(persistent_ecc_srk()),
                LinuxTpmParentSrk::Persistent0x81000001,
            ),
            (
                "persistent_rsa_2048_srk",
                Some(persistent_rsa_srk(2048)),
                LinuxTpmParentSrk::Persistent0x81000001,
            ),
            (
                "non_storage_at_0x81000001",
                Some(key_template()),
                LinuxTpmParentSrk::TransientOwnerEccP256,
            ),
        ] {
            let tpm = FakeTpm::new();
            if let Some(template) = persistent {
                tpm.persist(template);
            }
            let secret_store = Arc::new(CountingSecretStore::wrap(Arc::new(NoSecretStore)));
            let backend = linux_backend(&tpm, secret_store.clone(), false);
            let dir = tempfile::tempdir().unwrap();
            let custody = linux_custody(dir.path(), backend.clone());

            let controls = release_unattended_controls();
            let ProbeOutcome::Completed(report) =
                custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
            else {
                panic!("{label}: probe cancelled");
            };
            assert!(
                matches!(
                    report.capabilities.hardware_87,
                    Some(CapabilityProbeResult::ConfirmedUnsupported {
                        reason: UnsupportedReason::DeferredPlatformSupport,
                        ..
                    })
                ),
                "{label}: hardware 87 must be deferred"
            );
            assert!(
                matches!(
                    report.capabilities.hardware_65,
                    Some(CapabilityProbeResult::ConfirmedUnsupported {
                        reason: UnsupportedReason::DeferredPlatformSupport,
                        ..
                    })
                ),
                "{label}: hardware 65 must be deferred"
            );
            assert_eq!(
                report.capabilities.hybrid,
                Some(CapabilityProbeResult::Available {
                    storage_label: LINUX_HYBRID_STORAGE_LABEL.to_owned(),
                }),
                "{label}: hybrid must be available"
            );
            assert_eq!(
                tpm.loaded(),
                0,
                "{label}: probe must flush all transient handles"
            );

            let decision = report.evaluate(&controls, &PqIdentityPolicy::default());
            assert!(
                matches!(
                    decision,
                    SelectionDecision::Ready {
                        target: SelectedTarget::Hybrid,
                        ..
                    }
                ),
                "{label}: expected Ready(Hybrid), got {decision:?}"
            );

            let prepared = custody
                .prepare(PrepareRequest {
                    target: SelectedTarget::Hybrid,
                    grants_consent: None,
                })
                .expect("prepare hybrid");
            let verified = custody.verify(prepared).expect("verify hybrid");
            let installed = custody
                .install(verified, InstallMode::FirstUse)
                .expect("install hybrid");
            let original_fp = installed.loaded.fingerprint();

            // Check marker persisted inline under the exact expected parent, with no seed file.
            let StorageReference::LinuxHybrid {
                parent_srk,
                p256_private_blob,
                p256_public_blob,
                ml_dsa_65_sealed_private_blob,
                ml_dsa_65_sealed_public_blob,
            } = &installed.loaded.marker.marker.storage
            else {
                panic!("{label}: expected LinuxHybrid storage reference");
            };
            assert_eq!(*parent_srk, expected_srk, "{label}");
            assert!(!p256_private_blob.is_empty());
            assert!(!p256_public_blob.is_empty());
            assert!(!ml_dsa_65_sealed_private_blob.is_empty());
            assert!(!ml_dsa_65_sealed_public_blob.is_empty());
            for entry in std::fs::read_dir(dir.path()).unwrap() {
                let name = entry.unwrap().file_name().to_string_lossy().into_owned();
                assert!(
                    !name.ends_with(".seed") && !name.ends_with(".pk8"),
                    "{label}: unexpected plaintext file {name}"
                );
            }

            assert_both_hybrid_components_verified(&installed.loaded.signer, b"before-restart");

            // Drop custody and loaded signer completely (simulating server restart).
            drop(installed);
            drop(custody);
            assert_eq!(tpm.loaded(), 0, "{label}: drop must flush TPM handles");

            // Reload on a fresh IdentityCustody over the same data_dir.
            let unseals_before_load = tpm.calls(Command::Unseal);
            let primaries_before_load = tpm.calls(Command::CreatePrimary);
            let custody2 = linux_custody(dir.path(), backend.clone());
            let reloaded = custody2.load().expect("reload hybrid after restart");
            assert_eq!(reloaded.fingerprint(), original_fp, "{label}");
            assert_eq!(
                tpm.calls(Command::Unseal),
                unseals_before_load + 1,
                "{label}: ML-DSA-65 seed must be unsealed exactly once on load"
            );
            let expected_primaries =
                usize::from(expected_srk == LinuxTpmParentSrk::TransientOwnerEccP256);
            assert_eq!(
                tpm.calls(Command::CreatePrimary),
                primaries_before_load + expected_primaries,
                "{label}: transient SRK derived at most once per load for both halves"
            );

            // Repeated signatures after reload must NOT re-unseal the seed and must
            // prove both hybrid components.
            for i in 0..5u8 {
                let msg = [b"post-restart-msg-".as_slice(), &[i]].concat();
                assert_both_hybrid_components_verified(&reloaded.signer, &msg);
            }
            assert_eq!(
                tpm.calls(Command::Unseal),
                unseals_before_load + 1,
                "{label}: signing must never re-unseal the seed"
            );

            // Headless hybrid lifecycle must never touch Secret Service at all.
            assert_eq!(
                secret_store.calls(),
                0,
                "{label}: hybrid custody must never touch Secret Service"
            );
            // Persistent TPM slots must never be mutated (no TPM2_EvictControl / Command::Other).
            assert!(
                tpm.sent()
                    .iter()
                    .all(|cmd| !matches!(cmd, Command::Other(_))),
                "{label}: unexpected command sent: {:?}",
                tpm.sent()
            );

            drop(reloaded);
            drop(custody2);
            assert_eq!(tpm.loaded(), 0, "{label}: final drop must leave 0 loaded");
        }
    }

    /// Wrong parent (unpersisted, replaced with non-storage key, replaced with
    /// another storage key, flipped `parent_srk`, mixed-parent blobs, or cleared
    /// TPM) is refused permanently with zero leaked handles.
    #[test]
    fn linux_hybrid_wrong_parent_refused_for_good() {
        // 1. Created under persistent SRK, then SRK removed / replaced / different SRK.
        let tpm = FakeTpm::new();
        tpm.persist(persistent_ecc_srk());
        let backend = linux_backend(&tpm, Arc::new(NoSecretStore), false);
        let created_persistent = backend
            .create(BackendCreateTarget::Hybrid, "test")
            .expect("create under persistent SRK");
        drop(created_persistent.signer);

        // Remove persistent SRK -> HardwareRefusal.
        tpm.unpersist();
        assert!(matches!(
            backend.open(
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                &created_persistent.storage,
            ),
            Err(BackendError::Permanent {
                cause: PermanentLossCause::HardwareRefusal,
                ..
            })
        ));
        // Replace with non-storage key -> HardwareRefusal.
        tpm.persist(key_template());
        assert!(matches!(
            backend.open(
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                &created_persistent.storage,
            ),
            Err(BackendError::Permanent {
                cause: PermanentLossCause::HardwareRefusal,
                ..
            })
        ));
        // Replace with a DIFFERENT persistent storage key -> TPM_RC_INTEGRITY -> HardwareRefusal.
        tpm.persist(persistent_ecc_srk());
        assert!(matches!(
            backend.open(
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                &created_persistent.storage,
            ),
            Err(BackendError::Permanent {
                cause: PermanentLossCause::HardwareRefusal,
                ..
            })
        ));
        assert_eq!(tpm.loaded(), 0);

        // 2. Flip parent_srk in marker from Persistent -> Transient (wrong parent!).
        let mut flipped = created_persistent.storage.clone();
        if let StorageReference::LinuxHybrid { parent_srk, .. } = &mut flipped {
            *parent_srk = LinuxTpmParentSrk::TransientOwnerEccP256;
        }
        assert!(matches!(
            backend.open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &flipped),
            Err(BackendError::Permanent {
                cause: PermanentLossCause::HardwareRefusal,
                ..
            })
        ));
        assert_eq!(tpm.loaded(), 0);

        // 3. Mixed-parent tampering: P-256 wrapped under persistent SRK, sealed seed
        // wrapped under transient SRK (and vice versa) -> must fail closed!
        let created_p = backend
            .create(BackendCreateTarget::Hybrid, "persistent")
            .unwrap();
        drop(created_p.signer);
        tpm.unpersist();
        let created_t = backend
            .create(BackendCreateTarget::Hybrid, "transient")
            .unwrap();
        drop(created_t.signer);
        let StorageReference::LinuxHybrid {
            p256_private_blob: p_p256_priv,
            p256_public_blob: p_p256_pub,
            ml_dsa_65_sealed_private_blob: p_seal_priv,
            ml_dsa_65_sealed_public_blob: p_seal_pub,
            ..
        } = created_p.storage
        else {
            unreachable!();
        };
        let StorageReference::LinuxHybrid {
            p256_private_blob: t_p256_priv,
            p256_public_blob: t_p256_pub,
            ml_dsa_65_sealed_private_blob: t_seal_priv,
            ml_dsa_65_sealed_public_blob: t_seal_pub,
            ..
        } = created_t.storage.clone()
        else {
            unreachable!();
        };
        let mixed_sealed_from_other_parent = StorageReference::LinuxHybrid {
            parent_srk: LinuxTpmParentSrk::TransientOwnerEccP256,
            p256_private_blob: t_p256_priv.clone(),
            p256_public_blob: t_p256_pub.clone(),
            ml_dsa_65_sealed_private_blob: p_seal_priv,
            ml_dsa_65_sealed_public_blob: p_seal_pub,
        };
        assert!(matches!(
            backend.open(
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                &mixed_sealed_from_other_parent,
            ),
            Err(BackendError::Permanent {
                cause: PermanentLossCause::HardwareRefusal,
                ..
            })
        ));
        let mixed_p256_from_other_parent = StorageReference::LinuxHybrid {
            parent_srk: LinuxTpmParentSrk::TransientOwnerEccP256,
            p256_private_blob: p_p256_priv,
            p256_public_blob: p_p256_pub,
            ml_dsa_65_sealed_private_blob: t_seal_priv,
            ml_dsa_65_sealed_public_blob: t_seal_pub,
        };
        assert!(matches!(
            backend.open(
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                &mixed_p256_from_other_parent,
            ),
            Err(BackendError::Permanent {
                cause: PermanentLossCause::HardwareRefusal,
                ..
            })
        ));
        assert_eq!(tpm.loaded(), 0);

        // 4. Clearing the TPM refuses previously wrapped transient-parent hybrid keys.
        tpm.clear();
        assert!(matches!(
            backend.open(
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                &created_t.storage,
            ),
            Err(BackendError::Permanent {
                cause: PermanentLossCause::HardwareRefusal,
                ..
            })
        ));
        assert_eq!(tpm.loaded(), 0);
    }

    /// Corrupt blobs (truncated, swapped, bit-flipped private bytes, wrong
    /// unsealed length, swapped sealed seed producing wrong fingerprint, or
    /// foreign platform refs) fail closed permanently with zero leaked handles.
    #[test]
    fn linux_hybrid_corrupt_blobs_and_swapped_seed_fail_closed() {
        let tpm = FakeTpm::new();
        let backend = linux_backend(&tpm, Arc::new(NoSecretStore), false);
        let dir = tempfile::tempdir().unwrap();
        let custody = linux_custody(dir.path(), backend.clone());

        let prepared = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let verified = custody.verify(prepared).unwrap();
        let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
        let valid_storage = installed.loaded.marker.marker.storage.clone();
        let valid_fp = installed.loaded.fingerprint();
        drop(installed);
        drop(custody);

        let StorageReference::LinuxHybrid {
            parent_srk,
            p256_private_blob,
            p256_public_blob,
            ml_dsa_65_sealed_private_blob,
            ml_dsa_65_sealed_public_blob,
        } = valid_storage.clone()
        else {
            unreachable!();
        };

        // Truncated / malformed TPM2B framing and swapped P-256 <-> sealed blobs
        // must all fail locally with CorruptMaterial without touching the TPM.
        let local_corrupt_cases = [
            StorageReference::LinuxHybrid {
                parent_srk,
                p256_private_blob: vec![0, 9, 1],
                p256_public_blob: p256_public_blob.clone(),
                ml_dsa_65_sealed_private_blob: ml_dsa_65_sealed_private_blob.clone(),
                ml_dsa_65_sealed_public_blob: ml_dsa_65_sealed_public_blob.clone(),
            },
            StorageReference::LinuxHybrid {
                parent_srk,
                p256_private_blob: p256_private_blob.clone(),
                p256_public_blob: vec![0, 4, 0, 0],
                ml_dsa_65_sealed_private_blob: ml_dsa_65_sealed_private_blob.clone(),
                ml_dsa_65_sealed_public_blob: ml_dsa_65_sealed_public_blob.clone(),
            },
            StorageReference::LinuxHybrid {
                parent_srk,
                p256_private_blob: p256_private_blob.clone(),
                p256_public_blob: p256_public_blob.clone(),
                ml_dsa_65_sealed_private_blob: vec![0, 5, 1],
                ml_dsa_65_sealed_public_blob: ml_dsa_65_sealed_public_blob.clone(),
            },
            StorageReference::LinuxHybrid {
                parent_srk,
                p256_private_blob: p256_private_blob.clone(),
                p256_public_blob: p256_public_blob.clone(),
                ml_dsa_65_sealed_private_blob: ml_dsa_65_sealed_private_blob.clone(),
                ml_dsa_65_sealed_public_blob: vec![0, 2, 0, 0],
            },
            // Swapped public blobs (P-256 placed in sealed slot and vice versa).
            StorageReference::LinuxHybrid {
                parent_srk,
                p256_private_blob: p256_private_blob.clone(),
                p256_public_blob: p256_public_blob.clone(),
                ml_dsa_65_sealed_private_blob: ml_dsa_65_sealed_private_blob.clone(),
                ml_dsa_65_sealed_public_blob: p256_public_blob.clone(),
            },
            StorageReference::LinuxHybrid {
                parent_srk,
                p256_private_blob: p256_private_blob.clone(),
                p256_public_blob: ml_dsa_65_sealed_public_blob.clone(),
                ml_dsa_65_sealed_private_blob: ml_dsa_65_sealed_private_blob.clone(),
                ml_dsa_65_sealed_public_blob: ml_dsa_65_sealed_public_blob.clone(),
            },
        ];
        let calls_before = tpm.sent().len();
        for case in local_corrupt_cases {
            let err = backend
                .open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &case)
                .unwrap_err();
            assert!(
                matches!(
                    err,
                    BackendError::Permanent {
                        cause: PermanentLossCause::CorruptMaterial,
                        ..
                    }
                ),
                "expected CorruptMaterial, got {err:?}"
            );
        }
        assert_eq!(
            tpm.sent().len(),
            calls_before,
            "corrupt blobs never hit TPM"
        );

        // Bit-flipped ciphertext inside valid TPM2B framing -> TPM rejects with TPM_RC_INTEGRITY.
        let mut flipped_sealed_priv = ml_dsa_65_sealed_private_blob.clone();
        let last = flipped_sealed_priv.len() - 1;
        flipped_sealed_priv[last] ^= 0xFF;
        assert!(matches!(
            backend.open(
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                &StorageReference::LinuxHybrid {
                    parent_srk,
                    p256_private_blob: p256_private_blob.clone(),
                    p256_public_blob: p256_public_blob.clone(),
                    ml_dsa_65_sealed_private_blob: flipped_sealed_priv,
                    ml_dsa_65_sealed_public_blob: ml_dsa_65_sealed_public_blob.clone(),
                },
            ),
            Err(BackendError::Permanent {
                cause: PermanentLossCause::HardwareRefusal,
                ..
            })
        ));
        let mut flipped_p256_priv = p256_private_blob.clone();
        let last = flipped_p256_priv.len() - 1;
        flipped_p256_priv[last] ^= 0xFF;
        assert!(matches!(
            backend.open(
                IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                &StorageReference::LinuxHybrid {
                    parent_srk,
                    p256_private_blob: flipped_p256_priv,
                    p256_public_blob: p256_public_blob.clone(),
                    ml_dsa_65_sealed_private_blob: ml_dsa_65_sealed_private_blob.clone(),
                    ml_dsa_65_sealed_public_blob: ml_dsa_65_sealed_public_blob.clone(),
                },
            ),
            Err(BackendError::Permanent {
                cause: PermanentLossCause::HardwareRefusal,
                ..
            })
        ));
        assert_eq!(tpm.loaded(), 0);

        // Unsealed seed with wrong length (e.g. 16 bytes) -> CorruptMaterial, handles flushed.
        tpm.override_next_unseal(vec![0x42; 16]);
        assert!(matches!(
            backend.open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &valid_storage),
            Err(BackendError::Permanent {
                cause: PermanentLossCause::CorruptMaterial,
                ..
            })
        ));
        assert_eq!(tpm.loaded(), 0);

        // Swapped sealed seed from a SECOND valid hybrid identity under the same parent:
        // TPM unseals it cleanly, but IdentityCustody::load() catches the full 32-byte
        // fingerprint mismatch!
        let second = backend
            .create(BackendCreateTarget::Hybrid, "other")
            .unwrap();
        drop(second.signer);
        let StorageReference::LinuxHybrid {
            ml_dsa_65_sealed_private_blob: other_seal_priv,
            ml_dsa_65_sealed_public_blob: other_seal_pub,
            ..
        } = second.storage
        else {
            unreachable!();
        };
        let swapped_marker = IdentityMarker::new(
            IdentityKind::HybridMlDsa65EcdsaP256Sha512,
            valid_fp,
            StorageReference::LinuxHybrid {
                parent_srk,
                p256_private_blob,
                p256_public_blob,
                ml_dsa_65_sealed_private_blob: other_seal_priv,
                ml_dsa_65_sealed_public_blob: other_seal_pub,
            },
        )
        .unwrap();
        std::fs::write(
            dir.path().join("server-identity.json"),
            swapped_marker.to_json_bytes().unwrap(),
        )
        .unwrap();
        let custody2 = linux_custody(dir.path(), backend.clone());
        let Err(CustodyFailure::Problem(problem)) = custody2.load() else {
            panic!("swapped sealed seed must fail fingerprint verification");
        };
        assert_eq!(
            problem.disposition,
            RecoveryDisposition::ConfirmedPermanentLoss
        );
        assert_eq!(
            problem.permanent_cause,
            Some(PermanentLossCause::FingerprintMismatch)
        );
        assert_eq!(tpm.loaded(), 0);

        // Foreign platform refs fail closed without touching the TPM.
        let calls_before = tpm.sent().len();
        for foreign in [
            StorageReference::MacosHybrid {
                p256_enclave_item: ItemId::random(),
                p256_envelope_checksum: "0".repeat(64),
                ml_dsa_65_keychain_item: ItemId::random(),
            },
            StorageReference::WindowsHybrid {
                p256_tpm_item: ItemId::random(),
                ml_dsa_65: crate::serving::identity_marker::WindowsSoftwareRef::SoftwareKsp {
                    item: ItemId::random(),
                },
            },
        ] {
            assert!(matches!(
                backend.open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &foreign),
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
        assert_eq!(tpm.sent().len(), calls_before);
    }

    /// Suspend-like handle loss (TPM handle invalidation, `TPM_RC_REFERENCE_H0`,
    /// `EIO`/`ENODEV`, and kernel resource manager `EINVAL`/`ENOENT`/`EFAULT`)
    /// reopens `/dev/tpmrm0` and reloads ONLY the TPM P-256 signing key without
    /// re-unsealing the ML-DSA-65 seed; transient reopen failure keeps the
    /// identity alive for retry, while clearing the TPM while suspended causes
    /// immediate whole-identity invalidation discarding both hybrid halves.
    #[test]
    fn linux_hybrid_suspend_like_handle_loss_reloads_p256_without_reunsealing() {
        let tpm = FakeTpm::new();
        tpm.behind_a_resource_manager();
        let backend = linux_backend(&tpm, Arc::new(NoSecretStore), false);
        let dir = tempfile::tempdir().unwrap();
        let custody = linux_custody(dir.path(), backend);

        let prepared = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Hybrid,
                grants_consent: None,
            })
            .unwrap();
        let verified = custody.verify(prepared).unwrap();
        let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
        let signer = installed.loaded.signer.clone();

        let unseals_after_install = tpm.calls(Command::Unseal);

        // Simulate suspend/resume wiping transient handles behind /dev/tpmrm0.
        tpm.invalidate_handles();
        assert_both_hybrid_components_verified(&signer, b"after-suspend-invalidate");
        assert_eq!(tpm.state().reopens, 1);
        assert_eq!(
            tpm.calls(Command::Unseal),
            unseals_after_install,
            "handle reload must NOT re-unseal the ML-DSA-65 seed"
        );

        // Simulate TPM_RC_REFERENCE_H0, EIO, ENODEV, and resource-manager ENOENT/EINVAL/EFAULT.
        for fault in [
            Fault::Code(TPM_RC_REFERENCE_H0),
            Fault::Errno(EIO),
            Fault::Errno(ENODEV),
            Fault::Errno(ENOENT),
            Fault::Errno(EINVAL),
            Fault::Errno(EFAULT),
        ] {
            tpm.fail_next(Command::Sign, fault);
            assert_both_hybrid_components_verified(&signer, b"after-fault");
        }
        assert_eq!(tpm.state().reopens, 7);
        assert_eq!(tpm.calls(Command::Unseal), unseals_after_install);

        // Transient reopen failure must return SignError::Transient without invalidating
        // the loaded identity, so the very next signature heals and succeeds.
        tpm.invalidate_handles();
        tpm.refuse_reopen(Refusal::Kind(io::ErrorKind::Other));
        let err = signer.sign(b"transient-reopen-fail").unwrap_err();
        assert!(
            err.is_transient(),
            "transient reopen failure must not invalidate identity: {err:?}"
        );
        assert!(matches!(
            custody.status().unwrap().record,
            IdentityRecordState::Present(_)
        ));
        assert_both_hybrid_components_verified(&signer, b"healed-after-transient-reopen");
        assert_eq!(tpm.calls(Command::Unseal), unseals_after_install);

        // Clearing the TPM while suspended causes permanent refusal on reload,
        // which immediately invalidates the ENTIRE loaded hybrid identity in
        // IdentityCustody (discarding both components while preserving marker).
        tpm.clear();
        let err = signer.sign(b"after-tpm-clear").unwrap_err();
        assert!(
            err.is_permanent(),
            "cleared TPM must fail permanently: {err:?}"
        );
        let status = custody.status().unwrap();
        assert!(!status.loaded, "invalidated identity must be unloaded");
        assert!(
            matches!(
                status.record,
                IdentityRecordState::Unusable {
                    problem: ref p,
                    ..
                } if p.disposition == RecoveryDisposition::ConfirmedPermanentLoss
            ),
            "status must report Unusable with ConfirmedPermanentLoss: {:?}",
            status.record
        );
        assert!(
            dir.path().join("server-identity.json").exists(),
            "marker stays intact until explicit recovery"
        );
        // Subsequent signing attempts on the invalidated generation fail closed immediately.
        assert!(
            signer
                .sign(b"must-stay-invalidated")
                .unwrap_err()
                .is_permanent()
        );
        drop(signer);
        drop(installed);
        assert_eq!(tpm.loaded(), 0);
    }

    /// Denied access, TPM lockout, busy exhaustion, missing TPM (native vs WSL2),
    /// ambiguous TPM failures, cancellation, and probe timeout all classify
    /// conservatively without false descent or handle leaks.
    #[test]
    fn linux_hybrid_denied_access_lockout_busy_and_ambiguous_failures() {
        let tpm = FakeTpm::new();
        let secret_store = Arc::new(FakeSecretStore::default());
        let backend = linux_backend(&tpm, secret_store.clone(), false);
        let dir = tempfile::tempdir().unwrap();
        let custody = linux_custody(dir.path(), backend.clone());
        let controls = release_unattended_controls();

        // Create a saved hybrid identity to test open() classifications as well,
        // then drop its signer so zero TPM handles are loaded before the checks.
        let created = backend
            .create(BackendCreateTarget::Hybrid, "saved")
            .unwrap();
        let saved_storage = created.storage;
        drop(created.signer);
        assert_eq!(tpm.loaded(), 0);

        // 1. PermissionDenied on /dev/tpmrm0 -> Blocked(PermissionDenied), forbids descent!
        tpm.refuse_open(Refusal::Kind(io::ErrorKind::PermissionDenied));
        let ProbeOutcome::Completed(report) =
            custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("probe cancelled");
        };
        assert!(matches!(
            report.capabilities.hybrid,
            Some(CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::PermissionDenied,
                ..
            })
        ));
        assert!(
            report.capabilities.software_system.is_none(),
            "PermissionDenied must stop probing and forbid descent to software"
        );
        tpm.refuse_open(Refusal::Kind(io::ErrorKind::PermissionDenied));
        assert!(matches!(
            backend.open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &saved_storage),
            Err(BackendError::Blocked {
                cause: CustodyBlockCause::PermissionDenied,
                ..
            })
        ));

        // 2. TPM_RC_LOCKOUT -> Blocked(TpmLockout), forbids descent.
        tpm.fail_next(Command::CreatePrimary, Fault::Code(TPM_RC_LOCKOUT));
        let ProbeOutcome::Completed(report) =
            custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("probe cancelled");
        };
        assert!(matches!(
            report.capabilities.hybrid,
            Some(CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::TpmLockout,
                ..
            })
        ));
        assert!(report.capabilities.software_system.is_none());
        tpm.fail_next(Command::Unseal, Fault::Code(TPM_RC_LOCKOUT));
        assert!(matches!(
            backend.open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &saved_storage),
            Err(BackendError::Blocked {
                cause: CustodyBlockCause::TpmLockout,
                ..
            })
        ));
        assert_eq!(tpm.loaded(), 0);

        // 3. Busy retries succeed when transient, fail as Blocked(Busy) when exhausted.
        tpm.fail_next(Command::Unseal, Fault::Code(TPM_RC_RETRY));
        tpm.fail_next(Command::Unseal, Fault::Code(TPM_RC_TESTING));
        let opened = backend
            .open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &saved_storage)
            .expect("two busy unseals succeed on third attempt");
        drop(opened);
        for code in [TPM_RC_RETRY, TPM_RC_OBJECT_MEMORY, TPM_RC_TESTING] {
            tpm.fail_next(Command::Unseal, Fault::Code(code));
        }
        assert!(matches!(
            backend.open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &saved_storage),
            Err(BackendError::Blocked {
                cause: CustodyBlockCause::Busy,
                ..
            })
        ));
        assert_eq!(tpm.loaded(), 0);

        // 4. Ambiguous TPM failures (TPM_RC_FAILURE, unknown RC, EPIPE, and TPM_RC_INTEGRITY
        // during SealSeed/UnsealNewSeed) -> Blocked, NEVER ConfirmedUnsupported or Permanent!
        for (cmd, fault) in [
            (Command::Create, Fault::Code(TPM_RC_FAILURE)),
            (Command::Create, Fault::Code(0x0B0F_0000)),
            (Command::Create, Fault::Errno(32)), // EPIPE
            (Command::Unseal, Fault::Code(TPM_RC_INTEGRITY_1)),
        ] {
            tpm.fail_next(cmd, fault);
            let ProbeOutcome::Completed(report) =
                custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
            else {
                panic!("probe cancelled");
            };
            assert!(
                matches!(
                    report.capabilities.hybrid,
                    Some(CapabilityProbeResult::Blocked {
                        cause: CustodyBlockCause::UnknownSupport,
                        ..
                    })
                ),
                "ambiguous probe failure ({cmd:?}, {fault:?}) must block, got {:?}",
                report.capabilities.hybrid
            );
            assert!(report.capabilities.software_system.is_none());
            assert_eq!(tpm.loaded(), 0);
        }
        for fault in [
            Fault::Code(TPM_RC_FAILURE),
            Fault::Code(0x0B0F_0000),
            Fault::Errno(32),
        ] {
            tpm.fail_next(Command::Unseal, fault);
            let err = backend
                .open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &saved_storage)
                .unwrap_err();
            assert!(
                matches!(
                    err,
                    BackendError::Blocked {
                        cause: CustodyBlockCause::Transient,
                        ..
                    }
                ),
                "ambiguous open failure ({fault:?}) must not be permanent loss: {err:?}"
            );
            assert_eq!(tpm.loaded(), 0);
        }

        // 5. Missing TPM (`NotFound`/`ENODEV`/`ENXIO`):
        //    - Probe confirms NoHardware (descending to software) with native vs WSL2 hint.
        //    - Open of an existing LinuxHybrid returns TemporarilyMissingDevice (RemediationOnly).
        for (in_wsl, expected_remedy_substr) in
            [(false, "/dev/tpmrm0"), (true, "WSL2 does not expose a TPM")]
        {
            let b = linux_backend(&tpm, secret_store.clone(), in_wsl);
            let c = linux_custody(dir.path(), b.clone());
            tpm.refuse_open(Refusal::Kind(io::ErrorKind::NotFound));
            let ProbeOutcome::Completed(report) =
                c.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
            else {
                panic!("probe cancelled");
            };
            let Some(CapabilityProbeResult::ConfirmedUnsupported {
                reason: UnsupportedReason::NoHardware,
                remedy: Some(remedy),
                ..
            }) = &report.capabilities.hybrid
            else {
                panic!("expected NoHardware: {:?}", report.capabilities.hybrid);
            };
            assert!(
                remedy.contains(expected_remedy_substr),
                "remedy={remedy:?} expected {expected_remedy_substr:?}"
            );
            assert!(
                report.capabilities.software_system.is_some(),
                "confirmed NoHardware must descend to software_system"
            );

            for refusal in [
                Refusal::Kind(io::ErrorKind::NotFound),
                Refusal::Errno(ENODEV),
                Refusal::Errno(ENXIO),
            ] {
                tpm.refuse_open(refusal);
                assert!(matches!(
                    b.open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &saved_storage),
                    Err(BackendError::Blocked {
                        cause: CustodyBlockCause::TemporarilyMissingDevice,
                        ..
                    })
                ));
            }
        }

        // 6. Probe budget timeout mid-probe flushes every transient handle cleanly.
        let slow_custody = IdentityCustody::new(IdentityCustodyConfig {
            data_dir: dir.path().to_path_buf(),
            channel: "test".to_owned(),
            warns_of_software: true,
            backend: backend.clone(),
            clock: Arc::new(SteppingClock::new(Duration::from_secs(3))),
            challenges: Arc::new(OsChallengeSource),
            write_file: Arc::new(crate::runtime::replace_private_file),
        });
        let ProbeOutcome::Completed(report) =
            slow_custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("expected TimedOut completion, not Cancelled");
        };
        assert!(report.timed_out);
        assert_eq!(tpm.loaded(), 0, "timed-out probe must flush handles");

        // 7. Cancelled probe leaves zero leaked handles.
        let cancel = ProbeCancellation::new();
        cancel.cancel();
        assert!(matches!(
            custody.probe(&controls, &cancel, &mut |_| {}),
            ProbeOutcome::Cancelled { .. }
        ));
        assert_eq!(tpm.loaded(), 0);
    }

    /// Standalone software ML-DSA-87 uses the Linux Secret Service keyring when
    /// available (cleaning up temporary probe items, handling locked/missing/
    /// corrupt items conservatively, and deleting on reset), and descends to
    /// consented owner-only file storage when neither TPM nor Secret Service is
    /// available (headless Linux without TPM).
    #[test]
    fn linux_standalone_software_ml_dsa_87_secret_service_and_consented_file() {
        let tpm = FakeTpm::new();
        let secret_store = Arc::new(FakeSecretStore::default());
        let backend = linux_backend(&tpm, secret_store.clone(), false);
        let dir = tempfile::tempdir().unwrap();
        let custody = linux_custody(dir.path(), backend.clone());

        // No TPM present -> probe descends to Secret Service (Available), and cleans up
        // its temporary probe item immediately.
        tpm.refuse_open(Refusal::Kind(io::ErrorKind::NotFound));
        let controls = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: Some(StrategyControl::Software),
            software_store: None,
            interaction: InteractionMode::Unattended,
        };
        let ProbeOutcome::Completed(report) =
            custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("probe cancelled");
        };
        assert_eq!(
            report.capabilities.software_system,
            Some(CapabilityProbeResult::Available {
                storage_label: LINUX_SECRET_SERVICE_LABEL.to_owned(),
            })
        );
        assert!(
            secret_store.contents().is_empty(),
            "temporary Secret Service probe item must be deleted"
        );

        // Create, verify, install, reload, sign, and verify standalone software ML-DSA-87
        // in Secret Service without touching the TPM at all.
        let tpm_opens_before = tpm.state().opens;
        let prepared = custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(SoftwareFallbackTier::System),
                grants_consent: Some(SoftwareFallbackTier::System),
            })
            .unwrap();
        let verified = custody.verify(prepared).unwrap();
        let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
        let StorageReference::LinuxSecretService { item } = installed.loaded.marker.marker.storage
        else {
            panic!("expected LinuxSecretService");
        };
        let fp = installed.loaded.fingerprint();
        drop(installed);
        drop(custody);

        let custody2 = linux_custody(dir.path(), backend.clone());
        let reloaded = custody2.load().unwrap();
        assert_eq!(reloaded.fingerprint(), fp);
        assert_eq!(reloaded.kind(), IdentityKind::SoftwareMlDsa87);
        let sig = reloaded.signer.sign(b"secret-service-msg").unwrap();
        reloaded
            .signer
            .identity()
            .verify(b"secret-service-msg", &sig)
            .unwrap();
        assert_eq!(
            tpm.state().opens,
            tpm_opens_before,
            "standalone ML-DSA-87 must not touch the TPM"
        );
        drop(reloaded);

        // Corrupt Secret Service item (wrong byte length) -> CorruptMaterial.
        secret_store.put(&item, "corrupt", &[1, 2, 3]).unwrap();
        assert!(matches!(
            backend.open(
                IdentityKind::SoftwareMlDsa87,
                &StorageReference::LinuxSecretService { item },
            ),
            Err(BackendError::Permanent {
                cause: PermanentLossCause::CorruptMaterial,
                ..
            })
        ));

        // Reset deletes the external Secret Service item; opening a missing item -> KeyErased.
        custody2.abandon_for_reset().unwrap();
        assert!(secret_store.contents().is_empty());
        assert!(matches!(
            backend.open(
                IdentityKind::SoftwareMlDsa87,
                &StorageReference::LinuxSecretService { item },
            ),
            Err(BackendError::Permanent {
                cause: PermanentLossCause::KeyErased,
                ..
            })
        ));

        // Locked Secret Service -> Blocked(StoreLocked), forbidding descent to file.
        let locked_backend = linux_backend(
            &tpm,
            Arc::new(ErrorSecretStore::plain(
                "its default collection is locked, and Shaman does not ask to unlock it",
            )),
            false,
        );
        let locked_custody = linux_custody(dir.path(), locked_backend.clone());
        let ProbeOutcome::Completed(report) =
            locked_custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("probe cancelled");
        };
        assert!(matches!(
            report.capabilities.software_system,
            Some(CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::StoreLocked,
                ..
            })
        ));
        assert!(matches!(
            locked_backend.open(
                IdentityKind::SoftwareMlDsa87,
                &StorageReference::LinuxSecretService { item },
            ),
            Err(BackendError::Blocked {
                cause: CustodyBlockCause::StoreLocked,
                ..
            })
        ));

        // Nested anyhow::Error chains (as SecretServiceStore::unopened produces when a
        // D-Bus session bus exists on headless systemd without a Secret Service daemon,
        // or when opening a session fails because the keyring is locked) must preserve
        // the inner cause when classifying both probe and open/create errors.
        let nested_headless_backend = linux_backend(
            &tpm,
            Arc::new(ErrorSecretStore::nested(
                "could not open a session with it on the D-Bus session bus",
                "no Secret Service is running on the D-Bus session bus",
            )),
            false,
        );
        let nested_headless_custody = linux_custody(dir.path(), nested_headless_backend);
        let ProbeOutcome::Completed(report) =
            nested_headless_custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("probe cancelled");
        };
        assert!(matches!(
            report.capabilities.software_system,
            Some(CapabilityProbeResult::ConfirmedUnsupported {
                reason: UnsupportedReason::NoPlatformStore,
                ..
            })
        ));

        let nested_locked_backend = linux_backend(
            &tpm,
            Arc::new(ErrorSecretStore::nested(
                "could not open a session with it on the D-Bus session bus",
                "what was asked of it is locked, and Shaman does not ask to unlock it",
            )),
            false,
        );
        let nested_locked_custody = linux_custody(dir.path(), nested_locked_backend.clone());
        let ProbeOutcome::Completed(report) =
            nested_locked_custody.probe(&controls, &ProbeCancellation::new(), &mut |_| {})
        else {
            panic!("probe cancelled");
        };
        assert!(matches!(
            report.capabilities.software_system,
            Some(CapabilityProbeResult::Blocked {
                cause: CustodyBlockCause::StoreLocked,
                ..
            })
        ));
        assert!(matches!(
            nested_locked_backend.open(
                IdentityKind::SoftwareMlDsa87,
                &StorageReference::LinuxSecretService { item },
            ),
            Err(BackendError::Blocked {
                cause: CustodyBlockCause::StoreLocked,
                ..
            })
        ));

        // Headless Linux without TPM or D-Bus Secret Service -> NoPlatformStore ->
        // consented owner-only file works cleanly via IdentityCustody.
        let headless_dir = tempfile::tempdir().unwrap();
        let headless_backend = linux_backend(
            &tpm,
            Arc::new(ErrorSecretStore::plain(
                "no D-Bus session bus, or no Secret Service on it, was found",
            )),
            false,
        );
        let headless_custody = linux_custody(headless_dir.path(), headless_backend);
        tpm.refuse_open(Refusal::Kind(io::ErrorKind::NotFound));
        let ProbeOutcome::Completed(report) = headless_custody.probe(
            &release_unattended_controls(),
            &ProbeCancellation::new(),
            &mut |_| {},
        ) else {
            panic!("probe cancelled");
        };
        assert!(matches!(
            report.capabilities.hybrid,
            Some(CapabilityProbeResult::ConfirmedUnsupported {
                reason: UnsupportedReason::NoHardware,
                ..
            })
        ));
        assert!(matches!(
            report.capabilities.software_system,
            Some(CapabilityProbeResult::ConfirmedUnsupported {
                reason: UnsupportedReason::NoPlatformStore,
                ..
            })
        ));

        let file_controls = IdentityControls {
            build: IdentityBuildKind::Release,
            strategy: Some(StrategyControl::Software),
            software_store: Some(SoftwareStoreControl::File),
            interaction: InteractionMode::Unattended,
        };
        let decision = report.evaluate(&file_controls, &PqIdentityPolicy::default());
        assert!(matches!(
            decision,
            SelectionDecision::Ready {
                target: SelectedTarget::Software(SoftwareFallbackTier::File),
                ..
            }
        ));
        let prepared = headless_custody
            .prepare(PrepareRequest {
                target: SelectedTarget::Software(SoftwareFallbackTier::File),
                grants_consent: Some(SoftwareFallbackTier::File),
            })
            .unwrap();
        let verified = headless_custody.verify(prepared).unwrap();
        let installed = headless_custody
            .install(verified, InstallMode::FirstUse)
            .unwrap();
        assert!(matches!(
            installed.loaded.marker.marker.storage,
            StorageReference::SoftwareFile { .. }
        ));
        let sig = installed.loaded.signer.sign(b"file-msg").unwrap();
        installed
            .loaded
            .signer
            .identity()
            .verify(b"file-msg", &sig)
            .unwrap();
    }

    /// Permanent ML-DSA-65 component [`SignError`]s wrapped through
    /// `LoadedHybridKey::sign` / `HardwareError::Transient` are preserved as
    /// [`SignError::Permanent`] so `IdentityCustody` invalidates the entire
    /// loaded hybrid identity (ADR-0116), while transient errors stay transient.
    #[test]
    fn hybrid_signing_preserves_permanent_ml_dsa_sign_error() {
        let perm = anyhow::Error::new(HardwareError::Transient(anyhow::Error::new(
            SignError::permanent("ML-DSA-65 signing failed permanently"),
        )));
        assert_eq!(
            sign_error_from_hardware_anyhow(perm),
            SignError::permanent("ML-DSA-65 signing failed permanently")
        );

        let trans = anyhow::Error::new(HardwareError::Transient(anyhow::Error::new(
            SignError::transient("OS cryptographic random source failed"),
        )));
        assert_eq!(
            sign_error_from_hardware_anyhow(trans),
            SignError::transient("OS cryptographic random source failed")
        );

        let hw_refusal = anyhow::Error::new(HardwareError::PermanentRefusal(
            PermanentLossReason::LinuxTpmIntegrity,
        ));
        assert!(sign_error_from_hardware_anyhow(hw_refusal).is_permanent());
    }

    /// The hardware a Server on Linux is given makes a key in this
    /// machine's TPM 2.0, signs with it as `ring` verifies, and opens it
    /// again from its ref alone. Nothing of it outlives the test: the TPM
    /// keeps nothing persistent of a key, and the kernel's resource manager
    /// unloads whatever the test left loaded once it closes the device. It
    /// needs a TPM this user may use, so it runs only by hand: `cargo
    /// nextest run --lib --run-ignored only -E 'test(dev_tpmrm0)'`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "touches this machine's /dev/tpmrm0"]
    fn dev_tpmrm0_store_makes_opens_and_signs_a_key() {
        let store = crate::serving::platform_hardware_key_store(HardwareSigning::default());
        assert_eq!(store.probe(), HardwareProbe::Available);
        let (key_ref, signer) = store.create("smoke test").unwrap();
        eprintln!("the key is wrapped under {:?}", parent_of_ref(&key_ref));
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
    }

    /// What runs against `swtpm`, a real TPM 2.0 emulator: each test starts
    /// one of its own over a state directory of its own, which nothing
    /// outlives. They need `swtpm` on `PATH`, so CI runs them on Linux
    /// alone: `cargo nextest run --run-ignored only -E 'test(swtpm)'`.
    #[cfg(unix)]
    mod swtpm {
        use std::{
            os::unix::net::UnixStream,
            path::{Path, PathBuf},
            process::{Child, Command as Process, Stdio},
            thread,
            time::Instant,
        };

        use tpm2_protocol::frame::{TpmEvictControlCommand, TpmEvictControlResponse};

        use super::*;
        use crate::{
            identity_admin::IdentityAdmin,
            pairing::{StoredRemote, fingerprint, relay::RELAYS_FILE},
            protocol::{
                IdentityBacking, IdentityCleared, IssueInviteRequest, RedeemInviteRequest, Remote,
                RemoteStatus, ServingSettings, SettingsSnapshot, Way,
            },
            runtime::IdentityStoreChoice,
            secret_store::FakeSecretStore,
            serving::{
                IdentityKeeping, IdentityKey, IdentityPolicy, Selection, ServingController,
                SoftwareFallbackTier,
            },
        };

        /// An `swtpm` of a test's own, killed once dropped, its state kept
        /// in a directory removed with it.
        struct Swtpm {
            directory: tempfile::TempDir,
            running: Option<Child>,
        }

        impl Swtpm {
            fn start() -> Self {
                let directory = tempfile::tempdir().unwrap();
                std::fs::create_dir(directory.path().join("state")).unwrap();
                let mut swtpm = Self {
                    directory,
                    running: None,
                };
                swtpm.launch();
                swtpm
            }

            fn state(&self) -> PathBuf {
                self.directory.path().join("state")
            }

            fn socket(&self) -> PathBuf {
                self.directory.path().join("tpm.sock")
            }

            fn log(&self) -> PathBuf {
                self.directory.path().join("swtpm.log")
            }

            /// Starts `swtpm` over the state directory, speaking raw TPM 2.0
            /// frames on its socket, started up already, and waits for it
            /// to answer there.
            fn launch(&mut self) {
                let _ = std::fs::remove_file(self.socket());
                let log = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.log())
                    .unwrap();
                let child = Process::new("swtpm")
                    .arg("socket")
                    .arg("--tpm2")
                    .arg("--tpmstate")
                    .arg(format!("dir={}", self.state().display()))
                    .arg("--server")
                    .arg(format!("type=unixio,path={}", self.socket().display()))
                    .args(["--flags", "not-need-init,startup-clear"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(log)
                    .spawn()
                    .expect("swtpm is on PATH");
                self.running = Some(child);
                let deadline = Instant::now() + Duration::from_secs(10);
                while UnixStream::connect(self.socket()).is_err() {
                    if let Some(exited) = self.running.as_mut().unwrap().try_wait().unwrap() {
                        panic!(
                            "swtpm exited {exited}: {}",
                            std::fs::read_to_string(self.log()).unwrap_or_default()
                        );
                    }
                    assert!(Instant::now() < deadline, "swtpm never answered");
                    thread::sleep(Duration::from_millis(10));
                }
            }

            fn stop(&mut self) {
                if let Some(mut child) = self.running.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }

            /// Stops `swtpm` and starts it again over the same state, as a
            /// machine restarting does.
            fn restart(&mut self) {
                self.stop();
                self.launch();
            }

            /// Stops `swtpm` and starts it again over a fresh state, as a
            /// TPM cleared, or another machine's, would be.
            fn wipe(&mut self) {
                self.stop();
                std::fs::remove_dir_all(self.state()).unwrap();
                std::fs::create_dir(self.state()).unwrap();
                self.launch();
            }

            fn device(&self) -> SwtpmDevice {
                SwtpmDevice(self.socket())
            }

            fn store(&self) -> LinuxTpmKeyStore<SwtpmDevice> {
                LinuxTpmKeyStore::new(Arc::new(self.device()), quick())
            }
        }

        impl Drop for Swtpm {
            fn drop(&mut self) {
                self.stop();
            }
        }

        /// An `swtpm`'s socket, as a TPM's device.
        struct SwtpmDevice(PathBuf);

        impl TpmDevice for SwtpmDevice {
            type Transport = SwtpmTransport;

            fn open(&self) -> io::Result<SwtpmTransport> {
                connect(&self.0)?;
                Ok(SwtpmTransport(self.0.clone()))
            }
        }

        /// A connection to the `swtpm` listening at `socket`. It takes one
        /// connection at a time and queues hardly any more, refusing the
        /// rest, so one refused is asked again shortly, for a while.
        fn connect(socket: &Path) -> io::Result<UnixStream> {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match UnixStream::connect(socket) {
                    Err(refused)
                        if refused.kind() == io::ErrorKind::ConnectionRefused
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(1));
                    }
                    connected => return connected,
                }
            }
        }

        /// The raw TPM 2.0 frames `swtpm --server type=unixio` speaks, as
        /// `/dev/tpmrm0` does. It answers one connection at a time, so
        /// each command is a connection of its own, and two transports
        /// open at once take turns; it has no resource manager, so what is
        /// loaded stays loaded between them, until flushed or `swtpm`
        /// stops.
        struct SwtpmTransport(PathBuf);

        impl TpmTransport for SwtpmTransport {
            fn transceive(&mut self, command: &[u8]) -> io::Result<Vec<u8>> {
                use std::io::Write as _;
                let mut stream = connect(&self.0)?;
                stream.write_all(command)?;
                read_frame(&mut stream)
            }

            fn reopen(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        /// Keeps a key of `template`, made under the owner hierarchy, at
        /// `0x81000001`, as the machine's tools would: what this store
        /// itself never does.
        fn persist(swtpm: &Swtpm, template: TpmtPublic) {
            let mut tpm = Tpm::new(swtpm.device().open().unwrap());
            let primary: tpm2_protocol::frame::TpmCreatePrimaryResponse = tpm
                .ask(
                    &TpmCreatePrimaryCommand {
                        handles: [TpmHandle::new(TpmRh::Owner.value())],
                        in_public: Tpm2bPublic { inner: template },
                        ..TpmCreatePrimaryCommand::default()
                    },
                    true,
                )
                .unwrap();
            let _: TpmEvictControlResponse = tpm
                .ask(
                    &TpmEvictControlCommand {
                        handles: [TpmHandle::new(TpmRh::Owner.value()), primary.handles[0]],
                        persistent_handle: TpmHandle::new(PERSISTENT_SRK),
                    },
                    true,
                )
                .unwrap();
            tpm.flush(primary.handles[0].value()).unwrap();
        }

        /// Evicts the persistent object at `0x81000001` in `swtpm`.
        fn unpersist(swtpm: &Swtpm) {
            let mut tpm = Tpm::new(swtpm.device().open().unwrap());
            let _: TpmEvictControlResponse = tpm
                .ask(
                    &TpmEvictControlCommand {
                        handles: [
                            TpmHandle::new(TpmRh::Owner.value()),
                            TpmHandle::new(PERSISTENT_SRK),
                        ],
                        persistent_handle: TpmHandle::new(PERSISTENT_SRK),
                    },
                    true,
                )
                .unwrap();
        }

        /// Asserts that `signature` is `public_key`'s ECDSA P-256 SHA-256
        /// signature of `message`, as TLS and a Relay verify one.
        fn assert_signed(public_key: &[u8], message: &[u8], signature: &[u8]) {
            ring::signature::UnparsedPublicKey::new(
                &ring::signature::ECDSA_P256_SHA256_ASN1,
                &public_key[26..],
            )
            .verify(message, signature)
            .expect("the signature verifies under the key");
        }

        /// What `swtpm` keeps loaded.
        fn loaded(swtpm: &Swtpm) -> usize {
            let mut tpm = Tpm::new(swtpm.device().open().unwrap());
            (0x8000_0000..0x8000_0010)
                .filter(|handle| tpm.read_public(*handle).is_ok())
                .count()
        }

        /// Makes a key in `swtpm`'s TPM under `parent`, signs with it as
        /// `ring` verifies, opens it again from its ref alone, and leaves
        /// nothing loaded: the key's ref.
        fn makes_signs_and_opens(swtpm: &Swtpm, parent: LinuxTpmParentSrk) -> HardwareKeyRef {
            let store = swtpm.store();
            assert_eq!(store.probe(), HardwareProbe::Available);
            let (key_ref, signer) = store.create("label").unwrap();
            assert_eq!(parent_of_ref(&key_ref), parent);
            let public_key = signer.public_key().to_vec();
            assert_eq!(public_key.len(), 91);
            assert_signed(&public_key, b"message", &signer.sign(b"message").unwrap());
            drop(signer);
            assert_eq!(loaded(swtpm), 0, "nothing is left loaded");

            let opened = store.open(&key_ref).unwrap();
            assert_eq!(opened.public_key(), public_key);
            assert_signed(&public_key, b"again", &opened.sign(b"again").unwrap());
            crate::pairing::IdentityMaterial::minted(opened).unwrap();
            assert_eq!(loaded(swtpm), 0, "nothing is left loaded");
            key_ref
        }

        /// A TPM keeping nothing at `0x81000001` makes a key under the
        /// storage key the TCG's template derives, which signs, and opens
        /// again.
        #[test]
        #[ignore = "requires swtpm on PATH"]
        fn swtpm_makes_a_key_under_a_derived_srk_where_none_persists() {
            let swtpm = Swtpm::start();
            makes_signs_and_opens(&swtpm, LinuxTpmParentSrk::TransientOwnerEccP256);
        }

        /// A TPM whose tools keep a storage key at `0x81000001` makes a key
        /// under it, which opens again under it.
        #[test]
        #[ignore = "requires swtpm on PATH"]
        fn swtpm_makes_a_key_under_the_persistent_srk_its_tools_keep() {
            let swtpm = Swtpm::start();
            persist(&swtpm, srk_template());
            makes_signs_and_opens(&swtpm, LinuxTpmParentSrk::Persistent0x81000001);
        }

        /// A TPM keeping a key at `0x81000001` that is no storage key makes
        /// a key under a derived storage key all the same.
        #[test]
        #[ignore = "requires swtpm on PATH"]
        fn swtpm_passes_over_a_persistent_key_that_is_no_storage_key() {
            let swtpm = Swtpm::start();
            persist(&swtpm, key_template());
            makes_signs_and_opens(&swtpm, LinuxTpmParentSrk::TransientOwnerEccP256);
        }

        /// Once the TPM restarts over the same state, as the machine does,
        /// the key still loaded in a signer is loaded again within its next
        /// signature, its storage key derived again as it was, and it
        /// opens again from its ref.
        #[test]
        #[ignore = "requires swtpm on PATH"]
        fn swtpm_loads_a_key_again_after_a_restart_over_the_same_state() {
            let mut swtpm = Swtpm::start();
            let store = swtpm.store();
            let (key_ref, signer) = store.create("label").unwrap();
            let public_key = signer.public_key().to_vec();

            swtpm.restart();
            assert_signed(&public_key, b"message", &signer.sign(b"message").unwrap());
            drop(signer);

            swtpm.restart();
            let opened = store.open(&key_ref).unwrap();
            assert_eq!(opened.public_key(), public_key);
            assert_signed(&public_key, b"again", &opened.sign(b"again").unwrap());
        }

        /// Once the TPM's state is wiped, as clearing it, or copying the
        /// marker to another machine, does, the key is refused for good as
        /// the TPM refuses it (`TPM_RC_INTEGRITY`).
        #[test]
        #[ignore = "requires swtpm on PATH"]
        fn swtpm_refuses_a_key_for_good_once_its_state_is_wiped() {
            let mut swtpm = Swtpm::start();
            let store = swtpm.store();
            let (key_ref, signer) = store.create("label").unwrap();
            drop(signer);

            swtpm.wipe();
            let refused = store.open(&key_ref).err().unwrap();
            assert!(
                matches!(
                    refused,
                    HardwareError::PermanentRefusal(PermanentLossReason::LinuxTpmIntegrity)
                ),
                "{refused:?}"
            );
            assert_eq!(loaded(&swtpm), 0, "the derived storage key is flushed");

            let key = WrappedKey::named_by(&key_ref).unwrap();
            let (private, public) = key.blobs().unwrap();
            let mut tpm = Tpm::new(swtpm.device().open().unwrap());
            let parent = tpm.derive_srk().unwrap();
            let Err(TpmFailure::Answered(code)) = tpm.load(parent, private, public) else {
                panic!("the TPM refuses the key");
            };
            tpm.flush(parent).unwrap();
            assert_eq!(code.base(), Some(TpmRcBase::Integrity), "{code}");
        }

        /// Keeping a Server's identity key as `selection` says, in `swtpm`'s
        /// TPM where it keeps one in hardware.
        fn keeping(swtpm: &Swtpm, selection: Selection) -> IdentityKeeping {
            IdentityKeeping {
                store: Arc::new(FakeSecretStore::default()),
                hardware: Arc::new(swtpm.store()),
                selection,
                channel: "test".to_owned(),
                store_timeout: Duration::from_secs(10),
            }
        }

        /// Serving with its listener on loopback at `port`, as Settings ask
        /// for it: any port the system gives, where it is 0.
        fn serving_on_loopback(port: u16) -> ServingSettings {
            ServingSettings {
                enabled: true,
                listener: true,
                port,
                bind_address: std::net::Ipv4Addr::LOCALHOST.into(),
                relays: Vec::new(),
            }
        }

        /// What the JSON file `file` in `directory` holds.
        fn read(directory: &Path, file: &str) -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(directory.join(file)).unwrap()).unwrap()
        }

        /// A Server redeeming an Invite `serving` issues, over a real TLS
        /// 1.3 handshake its TPM signs for: the redeeming Server, its data
        /// directory, and the Remote it now has.
        async fn redeemed_from(
            serving: &ServingController,
        ) -> (ServingController, tempfile::TempDir, Remote) {
            let invite = serving
                .issue_invite(IssueInviteRequest::offering(vec![Way::Direct(
                    serving.address().unwrap(),
                )]))
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message))
                .invite;
            let data = tempfile::tempdir().unwrap();
            let redeeming = ServingController::for_tests(
                data.path(),
                IdentityKey::new(data.path()),
                "http://127.0.0.1:9",
            );
            let remote = redeeming
                .redeemer()
                .redeem_invite(RedeemInviteRequest {
                    invite,
                    name: Some("workstation".to_owned()),
                    ways: Vec::new(),
                    pair_back: false,
                })
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message));
            (redeeming, data, remote)
        }

        /// The Server `peer`, over `data`, reaching each of its Remotes at
        /// `address`, where its Serving Server listens now: itself, where
        /// that is where it reaches them already, and otherwise started again
        /// over its records with each Remote's way rewritten, as a Peer finds
        /// a Serving Server moved to another port.
        async fn reaching(
            peer: ServingController,
            data: &Path,
            address: std::net::SocketAddr,
        ) -> ServingController {
            let path = data.join("remotes.json");
            let mut remotes: Vec<StoredRemote> =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            if remotes
                .iter()
                .all(|stored| stored.remote.ways == [Way::Direct(address)])
            {
                return peer;
            }
            peer.shutdown().await;
            for stored in &mut remotes {
                stored.remote.ways = vec![Way::Direct(address)];
                stored.answered.clear();
            }
            std::fs::write(&path, serde_json::to_vec(&remotes).unwrap()).unwrap();
            ServingController::for_tests(data, IdentityKey::new(data), "http://127.0.0.1:9")
        }

        /// Asserts that the key `public_key` proves itself to a Relay, as
        /// `identity` signs.
        async fn proves_itself_to_a_relay(identity: &IdentityKey, public_key: &[u8]) {
            let signer = identity.signer().await.unwrap();
            let relay = "wss://relay.example";
            let nonce = [7; shaman_relay_protocol::NONCE_LEN];
            let proof = signer
                .sign(&shaman_relay_protocol::proof_message(
                    relay, &nonce, public_key,
                ))
                .unwrap();
            assert_eq!(
                shaman_relay_protocol::verify_proof(relay, public_key, &nonce, &proof),
                Ok(())
            );
        }

        /// A Server whose identity key `SHAMAN_IDENTITY_STORE=hardware`
        /// keeps in the TPM makes it there at its first use, marks it as
        /// kept there inline, Serves an Invite whose redeeming Server pins
        /// it over a real TLS 1.3 handshake the TPM signs for, and proves
        /// itself to a Relay by it, on a runtime with workers to spare, as
        /// a Server's is.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[ignore = "requires swtpm on PATH"]
        async fn swtpm_keeps_a_servers_identity_key_through_tls_and_a_relay_proof() {
            let swtpm = Swtpm::start();
            let serving_data = tempfile::tempdir().unwrap();
            let identity = IdentityKey::kept_in(
                serving_data.path(),
                keeping(&swtpm, Selection::chosen(IdentityStoreChoice::Hardware)),
            );
            let public_key = identity.public_key().await.unwrap();
            let marker = read(serving_data.path(), "server-identity.json");
            assert_eq!(marker["kept_in"], "linux_tpm");
            assert_eq!(marker["parent_srk"], "transient_owner_ecc_p256");
            assert!(
                !serving_data.path().join("server-identity.pk8").exists(),
                "no key is kept in the data directory"
            );

            let serving = ServingController::for_tests(
                serving_data.path(),
                identity.clone(),
                "http://127.0.0.1:9",
            );
            serving.adopt(serving_on_loopback(0)).await.unwrap();
            let (redeeming, _redeeming_data, remote) = redeemed_from(&serving).await;
            assert_eq!(remote.fingerprint, fingerprint(&public_key));
            proves_itself_to_a_relay(&identity, &public_key).await;

            serving.shutdown().await;
            redeeming.shutdown().await;
        }

        /// A release build's Server whose identity key its machine kept in
        /// the owner-only file, before its user could use the TPM, moves it
        /// into the TPM live, as `shaman server identity rotate --yes` and
        /// Move to hardware do: the Server goes on running, its Peer is
        /// revoked, its Relay Login ends while the Relay's entry and the
        /// choice to Serve through it stay, the file and the file the
        /// machine allowed go, and Serving starts again under the TPM's key,
        /// over which a new Peer pairs by a real TLS 1.3 handshake and the
        /// Server proves itself to a Relay. Starting again without the
        /// identity then ends that Pairing too, deletes the marker and
        /// leaves Serving stopped until the next use of a key makes one in
        /// the TPM. All of it on a runtime with workers to spare, as a
        /// Server's is.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[ignore = "requires swtpm on PATH"]
        async fn swtpm_takes_a_servers_identity_key_over_live_and_starts_again_without_it() {
            let swtpm = Swtpm::start();
            let serving_data = tempfile::tempdir().unwrap();
            let directory = serving_data.path();
            let old_key = IdentityKey::kept_in(
                directory,
                keeping(&swtpm, Selection::chosen(IdentityStoreChoice::File)),
            )
            .public_key()
            .await
            .unwrap();
            IdentityPolicy {
                allow_software: Some(SoftwareFallbackTier::File),
                ..IdentityPolicy::default()
            }
            .write(directory)
            .unwrap();
            assert_eq!(read(directory, "server-identity.json")["kept_in"], "file");
            // A Relay this Server is logged in at and Serves through, which
            // takes connections and never answers.
            let relay_listener =
                std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
            let relay = format!("http://{}", relay_listener.local_addr().unwrap());
            std::fs::write(
                directory.join(RELAYS_FILE),
                serde_json::to_vec(&serde_json::json!([
                    {"address": relay, "logged_in": true, "serve_through": true},
                ]))
                .unwrap(),
            )
            .unwrap();

            let identity =
                IdentityKey::kept_in(directory, keeping(&swtpm, Selection::ReleaseBuild));
            let serving =
                ServingController::for_tests(directory, identity.clone(), "http://127.0.0.1:9");
            serving.adopt(serving_on_loopback(0)).await.unwrap();
            // Serving started again asks for the port it has, so a Peer
            // finds it there, unless another takes it meanwhile.
            let mut settings = SettingsSnapshot::default();
            settings.settings.serving = serving_on_loopback(serving.address().unwrap().port());
            let settings = tokio::sync::watch::Sender::new(settings);
            let admin = IdentityAdmin::for_tests(
                identity.clone(),
                serving.clone(),
                Some(settings.subscribe()),
                true,
            );
            assert_eq!(identity.public_key().await.unwrap(), old_key);
            let (old_peer, old_peer_data, old_remote) = redeemed_from(&serving).await;
            assert_eq!(old_remote.fingerprint, fingerprint(&old_key));
            assert_eq!(serving.peer_count(), 1);

            let rotated = admin.rotate().await.unwrap();
            assert_eq!(rotated.old_fingerprint, Some(fingerprint(&old_key)));
            assert_eq!(
                rotated.cleared,
                IdentityCleared {
                    peers_cleared: 1,
                    remotes_cleared: 0,
                    relay_logins_cleared: 1,
                    remote_withdrawals_attempted: 0,
                    relay_forgets_attempted: 1,
                }
            );
            let new_key = identity.public_key().await.unwrap();
            assert_ne!(new_key, old_key);
            assert_eq!(
                rotated.status.backing,
                IdentityBacking::Hardware {
                    backend: "TPM 2.0".to_owned(),
                    fingerprint: fingerprint(&new_key),
                }
            );
            let marker = read(directory, "server-identity.json");
            assert_eq!(marker["kept_in"], "linux_tpm", "{marker}");
            assert_eq!(marker["fingerprint"], fingerprint(&new_key));
            assert!(
                !directory.join("server-identity.pk8").exists(),
                "the old key's file is deleted"
            );
            assert_eq!(
                read(directory, "server-identity-policy.json")["allow_software"],
                serde_json::Value::Null,
                "the file is no longer allowed"
            );
            assert_eq!(read(directory, "peers.json"), serde_json::json!([]));
            let relay_kept = serde_json::json!([
                {"address": relay, "logged_in": false, "login_needed": false, "serve_through": true},
            ]);
            assert_eq!(
                read(directory, RELAYS_FILE),
                relay_kept,
                "the Relay's entry stays, Served through, with no Login"
            );
            assert!(serving.is_serving(), "Serving starts again by itself");
            let old_peer =
                reaching(old_peer, old_peer_data.path(), serving.address().unwrap()).await;
            assert_eq!(
                old_peer
                    .redeemer()
                    .probe_remote(&old_remote.name)
                    .await
                    .unwrap_or_else(|failure| panic!("{}", failure.message))
                    .status,
                RemoteStatus::Revoked,
                "the Peer paired under the old key is revoked"
            );

            let (new_peer, _new_peer_data, new_remote) = redeemed_from(&serving).await;
            assert_eq!(new_remote.fingerprint, fingerprint(&new_key));
            assert_eq!(serving.peer_count(), 1);
            proves_itself_to_a_relay(&identity, &new_key).await;

            let reset = admin.reset().await.unwrap();
            assert_eq!(reset.old_fingerprint, Some(fingerprint(&new_key)));
            assert_eq!(
                reset.cleared,
                IdentityCleared {
                    peers_cleared: 1,
                    ..IdentityCleared::default()
                }
            );
            assert_eq!(reset.status.backing, IdentityBacking::None);
            assert!(!directory.join("server-identity.json").exists());
            assert!(!directory.join("server-identity.pk8").exists());
            assert_eq!(read(directory, "peers.json"), serde_json::json!([]));
            assert_eq!(read(directory, RELAYS_FILE), relay_kept);
            assert!(!serving.is_serving(), "Serving waits for a key");

            let next_key = identity.public_key().await.unwrap();
            assert_ne!(next_key, new_key, "the next use makes a new key");
            assert_eq!(
                read(directory, "server-identity.json")["kept_in"],
                "linux_tpm"
            );
            proves_itself_to_a_relay(&identity, &next_key).await;

            for server in [serving, old_peer, new_peer] {
                server.shutdown().await;
            }
        }

        fn swtpm_backend(swtpm: &Swtpm) -> Arc<LinuxIdentityBackend<SwtpmDevice>> {
            Arc::new(LinuxIdentityBackend::new(
                Arc::new(swtpm.device()),
                quick(),
                Arc::new(NoSecretStore),
                false,
            ))
        }

        /// Isolated `swtpm` round-trip under both transient derived SRK and
        /// persistent SRK at `0x81000001` (plus passing over a non-storage key
        /// at `0x81000001`): seals and unseals the ML-DSA-65 seed under the
        /// exact same TPM parent as P-256, proves both hybrid components after
        /// reload, leaves zero transient handles loaded, and never mutates
        /// persistent TPM slots.
        #[test]
        #[ignore = "requires swtpm on PATH"]
        fn swtpm_hybrid_round_trip_under_derived_and_persistent_srk() {
            for (label, setup_persistent, expected_srk) in [
                (
                    "transient_derived_srk",
                    None,
                    LinuxTpmParentSrk::TransientOwnerEccP256,
                ),
                (
                    "persistent_ecc_srk",
                    Some(srk_template()),
                    LinuxTpmParentSrk::Persistent0x81000001,
                ),
                (
                    "non_storage_persistent_ignored",
                    Some(key_template()),
                    LinuxTpmParentSrk::TransientOwnerEccP256,
                ),
            ] {
                let swtpm = Swtpm::start();
                if let Some(template) = setup_persistent {
                    persist(&swtpm, template);
                }
                let backend = swtpm_backend(&swtpm);
                let dir = tempfile::tempdir().unwrap();
                let custody = linux_custody(dir.path(), backend.clone());

                let ProbeOutcome::Completed(report) = custody.probe(
                    &release_unattended_controls(),
                    &ProbeCancellation::new(),
                    &mut |_| {},
                ) else {
                    panic!("{label}: probe cancelled");
                };
                assert_eq!(
                    report.capabilities.hybrid,
                    Some(CapabilityProbeResult::Available {
                        storage_label: LINUX_HYBRID_STORAGE_LABEL.to_owned(),
                    }),
                    "{label}"
                );
                assert_eq!(loaded(&swtpm), 0, "{label}: probe leaves nothing loaded");

                let prepared = custody
                    .prepare(PrepareRequest {
                        target: SelectedTarget::Hybrid,
                        grants_consent: None,
                    })
                    .unwrap();
                let verified = custody.verify(prepared).unwrap();
                let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
                let fp = installed.loaded.fingerprint();
                let StorageReference::LinuxHybrid { parent_srk, .. } =
                    installed.loaded.marker.marker.storage
                else {
                    panic!("{label}: expected LinuxHybrid");
                };
                assert_eq!(parent_srk, expected_srk, "{label}");
                assert_both_hybrid_components_verified(
                    &installed.loaded.signer,
                    b"swtpm-before-restart",
                );
                drop(installed);
                drop(custody);
                assert_eq!(loaded(&swtpm), 0, "{label}: nothing left loaded");

                // Reload after dropping everything and prove both components.
                let custody2 = linux_custody(dir.path(), backend);
                let reloaded = custody2.load().unwrap();
                assert_eq!(reloaded.fingerprint(), fp, "{label}");
                assert_both_hybrid_components_verified(&reloaded.signer, b"swtpm-after-reload");
                drop(reloaded);
                drop(custody2);
                assert_eq!(
                    loaded(&swtpm),
                    0,
                    "{label}: nothing left loaded after reload"
                );

                // Verify persistent slot 0x81000001 was never created when absent.
                if expected_srk == LinuxTpmParentSrk::TransientOwnerEccP256
                    && !label.contains("non_storage")
                {
                    let mut tpm = Tpm::new(swtpm.device().open().unwrap());
                    assert!(
                        tpm.read_public(PERSISTENT_SRK).is_err(),
                        "{label}: persistent slot 0x81000001 must never be mutated"
                    );
                }
            }
        }

        /// After `swtpm` restarts over the same state (flushing all transient
        /// handles, like suspend/resume or reboot), a loaded hybrid signer heals
        /// by reloading its TPM P-256 key on the next signature, and a fresh
        /// `IdentityCustody::load()` reloads and proves both hybrid components.
        #[test]
        #[ignore = "requires swtpm on PATH"]
        fn swtpm_hybrid_restart_and_suspend_like_handle_loss() {
            let mut swtpm = Swtpm::start();
            let backend = swtpm_backend(&swtpm);
            let dir = tempfile::tempdir().unwrap();
            let custody = linux_custody(dir.path(), backend.clone());

            let prepared = custody
                .prepare(PrepareRequest {
                    target: SelectedTarget::Hybrid,
                    grants_consent: None,
                })
                .unwrap();
            let verified = custody.verify(prepared).unwrap();
            let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
            let fp = installed.loaded.fingerprint();

            // Restart swtpm over the same state while the signer is loaded: all
            // transient handles vanish, forcing handle reload on next sign.
            swtpm.restart();
            assert_both_hybrid_components_verified(
                &installed.loaded.signer,
                b"swtpm-healed-after-restart",
            );
            drop(installed);
            drop(custody);
            assert_eq!(loaded(&swtpm), 0);

            // Restart again and reload cold from server-identity.json.
            swtpm.restart();
            let custody2 = linux_custody(dir.path(), backend);
            let reloaded = custody2.load().unwrap();
            assert_eq!(reloaded.fingerprint(), fp);
            assert_both_hybrid_components_verified(&reloaded.signer, b"swtpm-cold-reload");
            drop(reloaded);
            drop(custody2);
            assert_eq!(loaded(&swtpm), 0);
        }

        /// Isolated `swtpm` refuses wrong-parent blobs, mixed-parent blobs,
        /// missing/non-storage persistent SRK, bit-flipped private blobs, and
        /// wiped TPM state permanently with `ConfirmedPermanentLoss`, leaves
        /// zero leaked handles, and recovers cleanly after `abandon_for_reset`.
        #[test]
        #[ignore = "requires swtpm on PATH"]
        fn swtpm_hybrid_wrong_parent_corrupt_blobs_and_wipe_recovery() {
            let mut swtpm = Swtpm::start();
            // Persist an RSA-2048 SRK at 0x81000001 so Persistent0x81000001 and
            // TransientOwnerEccP256 are cryptographically distinct parents on
            // the same live TPM.
            persist(&swtpm, persistent_rsa_srk(2048));
            let backend = swtpm_backend(&swtpm);
            let dir = tempfile::tempdir().unwrap();
            let custody = linux_custody(dir.path(), backend.clone());

            let prepared = custody
                .prepare(PrepareRequest {
                    target: SelectedTarget::Hybrid,
                    grants_consent: None,
                })
                .unwrap();
            let verified = custody.verify(prepared).unwrap();
            let installed = custody.install(verified, InstallMode::FirstUse).unwrap();
            let persistent_storage = installed.loaded.marker.marker.storage.clone();
            drop(installed);
            drop(custody);

            let StorageReference::LinuxHybrid {
                parent_srk,
                p256_private_blob,
                p256_public_blob,
                ml_dsa_65_sealed_private_blob,
                ml_dsa_65_sealed_public_blob,
            } = persistent_storage.clone()
            else {
                unreachable!();
            };
            assert_eq!(parent_srk, LinuxTpmParentSrk::Persistent0x81000001);

            // 1. Live wrong-parent test BEFORE wipe: flipping parent_srk to
            // TransientOwnerEccP256 while the blobs are valid under the RSA-2048
            // persistent SRK must fail with TPM_RC_INTEGRITY -> HardwareRefusal.
            let wrong_parent = StorageReference::LinuxHybrid {
                parent_srk: LinuxTpmParentSrk::TransientOwnerEccP256,
                p256_private_blob: p256_private_blob.clone(),
                p256_public_blob: p256_public_blob.clone(),
                ml_dsa_65_sealed_private_blob: ml_dsa_65_sealed_private_blob.clone(),
                ml_dsa_65_sealed_public_blob: ml_dsa_65_sealed_public_blob.clone(),
            };
            assert!(matches!(
                backend.open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &wrong_parent),
                Err(BackendError::Permanent {
                    cause: PermanentLossCause::HardwareRefusal,
                    ..
                })
            ));
            assert_eq!(loaded(&swtpm), 0);

            // 2. Live mixed-parent test BEFORE wipe: evict 0x81000001 to create
            // a valid transient-SRK hybrid identity, confirm persistent_storage
            // fails when 0x81000001 is gone or replaced by a non-storage key,
            // then restore the deterministic RSA-2048 SRK at 0x81000001 and
            // confirm all four mixed-parent combinations fail closed while both
            // original identities still open cleanly.
            unpersist(&swtpm);
            assert!(matches!(
                backend.open(
                    IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                    &persistent_storage,
                ),
                Err(BackendError::Permanent {
                    cause: PermanentLossCause::HardwareRefusal,
                    ..
                })
            ));
            persist(&swtpm, key_template());
            assert!(matches!(
                backend.open(
                    IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                    &persistent_storage,
                ),
                Err(BackendError::Permanent {
                    cause: PermanentLossCause::HardwareRefusal,
                    ..
                })
            ));
            let transient_created = backend
                .create(BackendCreateTarget::Hybrid, "transient")
                .unwrap();
            drop(transient_created.signer);
            let StorageReference::LinuxHybrid {
                parent_srk: t_parent,
                p256_private_blob: t_p256_priv,
                p256_public_blob: t_p256_pub,
                ml_dsa_65_sealed_private_blob: t_seal_priv,
                ml_dsa_65_sealed_public_blob: t_seal_pub,
            } = transient_created.storage.clone()
            else {
                unreachable!();
            };
            assert_eq!(t_parent, LinuxTpmParentSrk::TransientOwnerEccP256);

            // Restore the deterministic RSA-2048 SRK at 0x81000001 so both
            // persistent_storage and transient_created.storage are simultaneously
            // valid on this live TPM.
            unpersist(&swtpm);
            persist(&swtpm, persistent_rsa_srk(2048));
            drop(
                backend
                    .open(
                        IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                        &persistent_storage,
                    )
                    .expect("persistent RSA-2048 hybrid still opens under restored SRK"),
            );
            drop(
                backend
                    .open(
                        IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                        &transient_created.storage,
                    )
                    .expect("transient ECC hybrid opens under derived SRK"),
            );

            for mixed in [
                StorageReference::LinuxHybrid {
                    parent_srk: LinuxTpmParentSrk::TransientOwnerEccP256,
                    p256_private_blob: t_p256_priv.clone(),
                    p256_public_blob: t_p256_pub.clone(),
                    ml_dsa_65_sealed_private_blob: ml_dsa_65_sealed_private_blob.clone(),
                    ml_dsa_65_sealed_public_blob: ml_dsa_65_sealed_public_blob.clone(),
                },
                StorageReference::LinuxHybrid {
                    parent_srk: LinuxTpmParentSrk::TransientOwnerEccP256,
                    p256_private_blob: p256_private_blob.clone(),
                    p256_public_blob: p256_public_blob.clone(),
                    ml_dsa_65_sealed_private_blob: t_seal_priv.clone(),
                    ml_dsa_65_sealed_public_blob: t_seal_pub.clone(),
                },
                StorageReference::LinuxHybrid {
                    parent_srk: LinuxTpmParentSrk::Persistent0x81000001,
                    p256_private_blob: p256_private_blob.clone(),
                    p256_public_blob: p256_public_blob.clone(),
                    ml_dsa_65_sealed_private_blob: t_seal_priv,
                    ml_dsa_65_sealed_public_blob: t_seal_pub,
                },
                StorageReference::LinuxHybrid {
                    parent_srk: LinuxTpmParentSrk::Persistent0x81000001,
                    p256_private_blob: t_p256_priv,
                    p256_public_blob: t_p256_pub,
                    ml_dsa_65_sealed_private_blob: ml_dsa_65_sealed_private_blob.clone(),
                    ml_dsa_65_sealed_public_blob: ml_dsa_65_sealed_public_blob.clone(),
                },
            ] {
                assert!(matches!(
                    backend.open(IdentityKind::HybridMlDsa65EcdsaP256Sha512, &mixed),
                    Err(BackendError::Permanent {
                        cause: PermanentLossCause::HardwareRefusal,
                        ..
                    })
                ));
                assert_eq!(loaded(&swtpm), 0);
            }

            // 3. Corrupt blobs on live TPM: bit-flipped sealed & P-256 private blobs
            // -> real swtpm returns TPM_RC_INTEGRITY -> HardwareRefusal.
            let mut bad_sealed = ml_dsa_65_sealed_private_blob.clone();
            let idx = bad_sealed.len() - 1;
            bad_sealed[idx] ^= 0xFF;
            assert!(matches!(
                backend.open(
                    IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                    &StorageReference::LinuxHybrid {
                        parent_srk,
                        p256_private_blob: p256_private_blob.clone(),
                        p256_public_blob: p256_public_blob.clone(),
                        ml_dsa_65_sealed_private_blob: bad_sealed,
                        ml_dsa_65_sealed_public_blob: ml_dsa_65_sealed_public_blob.clone(),
                    },
                ),
                Err(BackendError::Permanent {
                    cause: PermanentLossCause::HardwareRefusal,
                    ..
                })
            ));
            assert_eq!(loaded(&swtpm), 0);

            let mut bad_p256 = p256_private_blob;
            let idx = bad_p256.len() - 1;
            bad_p256[idx] ^= 0xFF;
            assert!(matches!(
                backend.open(
                    IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                    &StorageReference::LinuxHybrid {
                        parent_srk,
                        p256_private_blob: bad_p256,
                        p256_public_blob,
                        ml_dsa_65_sealed_private_blob,
                        ml_dsa_65_sealed_public_blob,
                    },
                ),
                Err(BackendError::Permanent {
                    cause: PermanentLossCause::HardwareRefusal,
                    ..
                })
            ));
            assert_eq!(loaded(&swtpm), 0);

            // 4. Wipe TPM state -> both persistent SRK and transient owner seed
            // are gone -> ConfirmedPermanentLoss on load, then explicit reset +
            // fresh hybrid identity recovers cleanly.
            swtpm.wipe();
            let custody2 = linux_custody(dir.path(), backend.clone());
            let Err(CustodyFailure::Problem(problem)) = custody2.load() else {
                panic!("wiped swtpm must fail load");
            };
            assert_eq!(
                problem.disposition,
                RecoveryDisposition::ConfirmedPermanentLoss
            );
            assert!(matches!(
                backend.open(
                    IdentityKind::HybridMlDsa65EcdsaP256Sha512,
                    &transient_created.storage,
                ),
                Err(BackendError::Permanent {
                    cause: PermanentLossCause::HardwareRefusal,
                    ..
                })
            ));
            assert_eq!(loaded(&swtpm), 0);

            // Explicit recovery: reset and create a fresh hybrid identity.
            custody2.abandon_for_reset().unwrap();
            let prepared = custody2
                .prepare(PrepareRequest {
                    target: SelectedTarget::Hybrid,
                    grants_consent: None,
                })
                .unwrap();
            let verified = custody2.verify(prepared).unwrap();
            let recovered = custody2.install(verified, InstallMode::FirstUse).unwrap();
            assert_both_hybrid_components_verified(&recovered.loaded.signer, b"swtpm-recovered");
            drop(recovered);
            drop(custody2);
            assert_eq!(loaded(&swtpm), 0);
        }
    }
}
