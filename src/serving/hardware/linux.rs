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
use tpm2_protocol::{
    TpmMarshal, TpmSized, TpmUnmarshal, TpmWriter,
    basic::{TpmBuffer, TpmHandle, TpmUint16},
    data::{
        Tpm2bPrivate, Tpm2bPublic, TpmAlgId, TpmEccCurve, TpmRc, TpmRcBase, TpmRh, TpmSt,
        TpmaObject, TpmsAuthCommand, TpmsEccParms, TpmsEccPoint, TpmsSchemeHash, TpmtEccScheme,
        TpmtKdfScheme, TpmtPublic, TpmtSigScheme, TpmtSymDef, TpmtTkHashcheck, TpmuAsymScheme,
        TpmuPublicId, TpmuPublicParms, TpmuSigScheme, TpmuSignature, TpmuSymKeyBits, TpmuSymMode,
    },
    frame::{
        TpmCreateCommand, TpmCreatePrimaryCommand, TpmFlushContextCommand, TpmFrame,
        TpmLoadCommand, TpmReadPublicCommand, TpmResponse, TpmSignCommand, TpmUnmarshalBody,
        tpm_marshal_command,
    },
};

use super::{
    HardwareCause, HardwareError, HardwareKeyRef, HardwareKeyStore, HardwareProbe, HardwareSigning,
    LinuxTpmParentSrk, PermanentLossReason, TPM,
    signer::{BUSY_ATTEMPTS, HandleFailure, HardwareSigner, SigningHandle, wait_out_busy},
};
use crate::{
    serving::p256_der::{ecdsa_der_from_rs, p256_spki_from_xy},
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
fn read_frame(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut frame = vec![0; FRAME_CAPACITY];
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
            frame.truncate(size);
            return Ok(frame);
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
    LoadKey,
    /// Load the key just made, which nothing records yet.
    LoadNewKey,
    Sign,
}

impl Doing {
    /// What was asked, as its user is told: "the TPM 2.0 could not ...".
    fn told(self) -> &'static str {
        match self {
            Self::ReadSrk => "read the storage key at 0x81000001",
            Self::DeriveSrk => "derive its storage root key",
            Self::MakeKey => "make a key",
            Self::LoadKey => "load the key",
            Self::LoadNewKey => "load the key it made",
            Self::Sign => "sign",
        }
    }
}

/// The hardware error `failure` to `doing` is: by its kind, and, for a key
/// the TPM refuses, by what was asked, as a refusal of a key's blob means
/// the key is lost only where it is a key the marker records: a key just
/// made that will not load is no key lost, as nothing records it.
fn hardware_error(failure: TpmFailure, doing: Doing) -> HardwareError {
    if let TpmFailure::Answered(code) = &failure {
        match code.base() {
            Some(TpmRcBase::Integrity | TpmRcBase::Value) if doing == Doing::LoadKey => {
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

    /// The TPM's answer to `command`, sent with the password session where
    /// it is `authorized`.
    fn ask<R: TpmUnmarshalBody>(
        &mut self,
        command: &impl TpmFrame,
        authorized: bool,
    ) -> Result<R, TpmFailure> {
        let unreadable = |what: &str, error: tpm2_protocol::TpmError| {
            TpmFailure::Unreadable(anyhow!("{what}: {error}"))
        };
        let mut frame = vec![0; FRAME_CAPACITY];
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
        let response = self
            .transport
            .transceive(&frame[..length])
            .map_err(TpmFailure::Io)?;
        let Some(code) = response.get(6..HEADER) else {
            return Err(TpmFailure::Unreadable(anyhow!(
                "the TPM gave a response of {} bytes, too few to be one",
                response.len()
            )));
        };
        let code = u32::from_be_bytes(code.try_into().expect("four bytes"));
        if code != 0 {
            return Err(TpmFailure::Answered(ResponseCode(code)));
        }
        TpmResponse::cast(&response)
            .and_then(TpmResponse::unmarshal::<R>)
            .map_err(|error| unreadable("the TPM's response could not be read", error))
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
    /// and `TPM2B_PUBLIC` are no key any TPM will load, however often it is
    /// asked, so the key is lost for good, as one the TPM refuses is
    /// (`LinuxTpmIntegrity`), and nothing is asked of the TPM: only a
    /// marker damaged since this store wrote it holds such blobs.
    fn blobs(&self) -> Result<(Tpm2bPrivate, Tpm2bPublic), HardwareError> {
        let read = || {
            Ok::<_, anyhow::Error>((
                unmarshalled::<Tpm2bPrivate>(&self.private_blob)
                    .map_err(|error| error.context("its private blob"))?,
                unmarshalled::<Tpm2bPublic>(&self.public_blob)
                    .map_err(|error| error.context("its public blob"))?,
            ))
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

/// The storage root key `key` was wrapped under, as it is now: the
/// persistent one gone, or no storage key any more, refuses the key for
/// good.
fn parent_of(
    tpm: &mut Tpm<impl TpmTransport>,
    key: &WrappedKey,
    backoff: Duration,
) -> Result<Parent, HardwareError> {
    match key.parent_srk {
        LinuxTpmParentSrk::Persistent0x81000001 => match at_persistent_srk(tpm, backoff)? {
            AtPersistentSrk::StorageKey => Ok(Parent::Persistent),
            AtPersistentSrk::OtherKey => Err(srk_mismatch("is no storage key any more")),
            AtPersistentSrk::Nothing => Err(srk_mismatch("is gone")),
        },
        LinuxTpmParentSrk::TransientOwnerEccP256 => derived_srk(tpm, backoff),
    }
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

#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, VecDeque},
        sync::Mutex,
    };

    use ring::{
        rand::SystemRandom,
        signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _},
    };
    use tpm2_protocol::{
        data::{
            TpmCc, TpmsAuthResponse, TpmsRsaParms, TpmsSignatureEcc, TpmtRsaScheme, TpmtSignature,
            TpmtTkCreation,
        },
        frame::{
            TpmCommand, TpmCreatePrimaryResponse, TpmCreateResponse, TpmFlushContextResponse,
            TpmLoadResponse, TpmReadPublicResponse, TpmSignResponse, tpm_marshal_response,
        },
    };

    use super::*;
    use crate::serving::hardware::HardwareSigning;

    /// The commands a [`FakeTpm`] answers, and any other it refuses.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Command {
        ReadPublic,
        CreatePrimary,
        Create,
        Load,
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
        /// A signing key, as its PKCS#8 bytes.
        Signing { pkcs8: Vec<u8>, public: TpmtPublic },
        /// Any other key, which wraps nothing.
        Other { public: TpmtPublic },
    }

    impl Object {
        fn public(&self) -> &TpmtPublic {
            match self {
                Self::Storage { public, .. }
                | Self::Signing { public, .. }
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
        /// Whether the TPM is reached through the kernel's resource
        /// manager, which fails a command naming a key it has no context
        /// of with `EINVAL`, rather than passing it to the TPM.
        resource_manager: bool,
        /// Every command, in turn, and whether it was authorized.
        calls: Vec<(Command, bool)>,
        /// The template each `CreatePrimary` and `Create` was given.
        templates: Vec<(Command, TpmtPublic)>,
        opens: usize,
        reopens: usize,
    }

    /// A TPM 2.0 held in memory for tests, speaking its frames as one does:
    /// each key a software key, and each storage key's wrapping no more
    /// than its seed beside the key, so a key made under another TPM's, or
    /// one since cleared, fails to load as it would. `ring` signs only
    /// messages, never a digest, so a fake key signs the digest it is given
    /// as its message: its signature verifies over the digest rather than
    /// the message it is of.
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

        /// The frame answering `command`, or the device's failure.
        fn answer(&self, command: &[u8]) -> io::Result<Vec<u8>> {
            let frame = TpmCommand::cast(command).expect("a well-formed command frame");
            let code = frame.cc().expect("a known command");
            let called = Command::of(code);
            let authorized = frame.tag().unwrap() == TpmSt::Sessions;
            let mut state = self.state();
            if state.resource_manager
                && let Some(handle) = frame.handles().unwrap().get(..4)
            {
                let handle = u32::from_be_bytes(handle.try_into().unwrap());
                if handle >> 24 == 0x80 && !state.transient.contains_key(&handle) {
                    return Err(io::Error::from_raw_os_error(EINVAL));
                }
            }
            state.calls.push((called, authorized));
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
                    let pkcs8 = new_key();
                    let mut public = asked.in_public.inner;
                    public.unique = TpmuPublicId::Ecc(point_of(&pkcs8));
                    let wrapped = [seed.to_be_bytes().as_slice(), &pkcs8].concat();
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
                    let (wrapped_under, pkcs8) = asked.in_private.split_at(8);
                    let public = asked.in_public.inner;
                    if wrapped_under != seed.to_be_bytes()
                        || public.unique != TpmuPublicId::Ecc(point_of(pkcs8))
                    {
                        return Ok(refusal(TPM_RC_INTEGRITY_1));
                    }
                    let handle = state.load(Object::Signing {
                        pkcs8: pkcs8.to_vec(),
                        public,
                    });
                    answered(
                        &TpmLoadResponse {
                            handles: [TpmHandle::new(handle)],
                            name: TpmBuffer::new(),
                        },
                        authorized,
                    )
                }
                Command::Sign => {
                    let asked: TpmSignCommand = frame.unmarshal().unwrap();
                    assert!(authorized, "the key is authorized");
                    let Some(Object::Signing { pkcs8, .. }) =
                        state.object(asked.handles[0].value()).cloned()
                    else {
                        return Ok(refusal(TPM_RC_HANDLE_1));
                    };
                    assert_eq!((*asked.digest).len(), 32, "a SHA-256 digest is signed");
                    assert_eq!(asked.in_scheme.scheme, TpmAlgId::Ecdsa);
                    assert_eq!(asked.validation.tag, TpmSt::HashCheck);
                    assert_eq!(asked.validation.hierarchy, TpmRh::Null);
                    let key = EcdsaKeyPair::from_pkcs8(
                        &ECDSA_P256_SHA256_FIXED_SIGNING,
                        &pkcs8,
                        &SystemRandom::new(),
                    )
                    .unwrap();
                    let signed = key.sign(&SystemRandom::new(), &asked.digest).unwrap();
                    let (r, s) = signed.as_ref().split_at(32);
                    answered(
                        &TpmSignResponse {
                            handles: [],
                            signature: TpmtSignature {
                                sig_alg: TpmAlgId::Ecdsa,
                                signature: TpmuSignature::Ecdsa(TpmsSignatureEcc {
                                    hash: TpmAlgId::Sha256,
                                    signature_r: TpmBuffer::try_from(r).unwrap(),
                                    signature_s: TpmBuffer::try_from(s).unwrap(),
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

    /// A fresh P-256 key's PKCS#8 bytes.
    fn new_key() -> Vec<u8> {
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
            .unwrap()
            .as_ref()
            .to_vec()
    }

    /// The point of the P-256 key `pkcs8` is.
    fn point_of(pkcs8: &[u8]) -> TpmsEccPoint {
        let key = EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            pkcs8,
            &SystemRandom::new(),
        )
        .unwrap();
        let point = key.public_key().as_ref();
        TpmsEccPoint {
            x: TpmBuffer::try_from(&point[1..33]).unwrap(),
            y: TpmBuffer::try_from(&point[33..]).unwrap(),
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

    /// Asserts that `signature` is `public_key`'s signature of `message`,
    /// as a [`FakeTpm`] key signs: over its SHA-256 digest, as its message.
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
                item: crate::serving::identity_store::ItemId::random(),
            },
            HardwareKeyRef::WindowsTpm {
                item: crate::serving::identity_store::ItemId::random(),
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
        for code in [TPM_RC_INTEGRITY_1, 0x9F, TPM_RC_VALUE_1, 0x84] {
            assert!(
                matches!(
                    hardware_error(answered(code), Doing::LoadKey),
                    HardwareError::PermanentRefusal(PermanentLossReason::LinuxTpmIntegrity)
                ),
                "{code:#x}"
            );
            for doing in [
                Doing::ReadSrk,
                Doing::DeriveSrk,
                Doing::MakeKey,
                Doing::LoadNewKey,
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
            identity_admin::{AdminRun, IdentityAdmin},
            pairing::{fingerprint, relay::RELAYS_FILE},
            protocol::{
                IdentityBacking, IdentityCleared, IssueInviteRequest, RedeemInviteRequest,
                RemoteStatus, ServingSettings, SettingsSnapshot, Way, WorkspacePaths,
            },
            relays::{RelayController, RelayTimings},
            runtime::IdentityStoreChoice,
            serving::{
                FakeIdentityStore, IdentityKeeping, IdentityKey, IdentityPolicy, Selection,
                ServingController, SoftwareFallbackTier,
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
            let (serving_data, redeeming_data) =
                (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let identity = IdentityKey::kept_in(
                serving_data.path(),
                IdentityKeeping {
                    store: Arc::new(FakeIdentityStore::default()),
                    hardware: Arc::new(swtpm.store()),
                    selection: Selection::Chosen(IdentityStoreChoice::Hardware),
                    channel: "test".to_owned(),
                    store_timeout: Duration::from_secs(10),
                },
            );
            let public_key = identity.public_key().await.unwrap();
            let marker: serde_json::Value = serde_json::from_slice(
                &std::fs::read(serving_data.path().join("server-identity.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(marker["kept_in"], "linux_tpm");
            assert_eq!(marker["parent_srk"], "transient_owner_ecc_p256");
            assert!(
                !serving_data.path().join("server-identity.pk8").exists(),
                "no key is kept in the data directory"
            );

            let serving =
                ServingController::for_tests(serving_data.path(), identity, "http://127.0.0.1:9");
            serving
                .adopt(ServingSettings {
                    enabled: true,
                    listener: true,
                    port: 0,
                    bind_address: std::net::Ipv4Addr::LOCALHOST.into(),
                    relays: Vec::new(),
                })
                .await
                .unwrap();
            let invite = serving
                .issue_invite(IssueInviteRequest {
                    ways: vec![Way::Direct(serving.address().unwrap())],
                })
                .await
                .unwrap_or_else(|failure| panic!("{}", failure.message))
                .invite;
            let redeeming = ServingController::for_tests(
                redeeming_data.path(),
                IdentityKey::new(redeeming_data.path()),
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
            assert_eq!(remote.fingerprint, fingerprint(&public_key));

            let signer = serving.identity_key().signer().await.unwrap();
            let relay = "wss://relay.example";
            let nonce = [7; shaman_relay_protocol::NONCE_LEN];
            let proof = signer
                .sign(&shaman_relay_protocol::proof_message(
                    relay,
                    &nonce,
                    &public_key,
                ))
                .unwrap();
            assert_eq!(
                shaman_relay_protocol::verify_proof(relay, &public_key, &nonce, &proof),
                Ok(())
            );

            serving.shutdown().await;
            redeeming.shutdown().await;
        }

        /// Serving with its listener on loopback at `port`, as Settings ask
        /// for it.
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
        ) -> (
            ServingController,
            tempfile::TempDir,
            crate::protocol::Remote,
        ) {
            let invite = serving
                .issue_invite(IssueInviteRequest {
                    ways: vec![Way::Direct(serving.address().unwrap())],
                })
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

        /// Asserts that the key `public_key` proves itself to a Relay, as
        /// `identity` signs.
        async fn proves_itself_to_a_relay(identity: &IdentityKey, public_key: &[u8]) {
            let signer = identity.signer().await.unwrap();
            let relay = "wss://relay.example";
            let nonce = [9; shaman_relay_protocol::NONCE_LEN];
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
            let keeping = |selection| IdentityKeeping {
                store: Arc::new(FakeIdentityStore::default()),
                hardware: Arc::new(swtpm.store()),
                selection,
                channel: "test".to_owned(),
                store_timeout: Duration::from_secs(10),
            };
            let old_key = IdentityKey::kept_in(
                directory,
                keeping(Selection::Chosen(IdentityStoreChoice::File)),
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

            let identity = IdentityKey::kept_in(directory, keeping(Selection::ReleaseBuild));
            let serving =
                ServingController::for_tests(directory, identity.clone(), "http://127.0.0.1:9");
            let relays = RelayController::new(
                directory,
                WorkspacePaths::default(),
                serving.clone(),
                RelayTimings {
                    answer_timeout: Duration::from_secs(30),
                    retry_initial: Duration::from_secs(30),
                    retry_max: Duration::from_secs(30),
                    heartbeat_interval: Duration::from_secs(30),
                    heartbeat_timeout: Duration::from_secs(30),
                },
                uuid::Uuid::new_v4(),
            )
            .unwrap();
            // A port of its own, so a Peer finds Serving there once it
            // starts again.
            let port = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let mut settings = SettingsSnapshot::default();
            settings.settings.serving = serving_on_loopback(port);
            let settings = tokio::sync::watch::Sender::new(settings);
            let admin = IdentityAdmin::new(
                identity.clone(),
                serving.clone(),
                relays,
                AdminRun {
                    settings: Some(settings.subscribe()),
                    release_build: true,
                    forget_budget: Duration::from_millis(100),
                },
            );
            serving.adopt(serving_on_loopback(port)).await.unwrap();
            assert_eq!(identity.public_key().await.unwrap(), old_key);
            let (old_peer, _old_peer_data, old_remote) = redeemed_from(&serving).await;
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
            assert_eq!(
                read(directory, RELAYS_FILE),
                serde_json::json!([
                    {"address": relay, "logged_in": false, "login_needed": false, "serve_through": true},
                ]),
                "the Relay's entry stays, Served through, with no Login"
            );
            assert!(serving.is_serving(), "Serving starts again by itself");
            assert_eq!(
                serving.address().unwrap().port(),
                port,
                "on the port it had"
            );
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
            assert_eq!(
                read(directory, RELAYS_FILE),
                serde_json::json!([
                    {"address": relay, "logged_in": false, "login_needed": false, "serve_through": true},
                ]),
            );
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
    }
}
