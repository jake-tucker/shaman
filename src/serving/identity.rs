//! A Server's identity key, which its Pairings pin and it proves itself to a
//! Relay by: where it is kept, and how it is got from there.
//!
//! A new key is kept where the Server's [`Selection`] says (ADR-0096): in the
//! platform's hardware, where it never leaves the chip; in the platform
//! credential store; or in an owner-only file in the Server's data directory.
//! A release build keeps it in hardware first, and in software only where the
//! hardware is unavailable and the machine's identity policy allows the one
//! tier it names, never silently; a debug build, or one Cargo runs, keeps it
//! quietly in the file; and `SHAMAN_IDENTITY_STORE` names the one store a new
//! key may be kept in. A key kept in software already is never moved into
//! hardware but by replacing it, and a build as it ships warns of it. A key
//! kept in the file — from before Shaman kept keys in the store, or from a
//! time the store did not answer (ADR-0050) — is moved into the store, as it
//! is, at the first load the store takes it, unless the file was chosen.
//! Either way the data directory keeps a marker, which holds nothing secret:
//! where the key is kept — the hardware's or the store's item, a TPM's
//! wrapped blobs, or the file — and the key's fingerprint. A key the marker
//! says is kept somewhere is never made anew, whatever stands in the way of
//! getting it: a new key would end every Pairing and Relay Login the Server
//! has. Nor is a key used before what the next load needs to get it again is
//! on the disk — the marker, and the file where it keeps the key — as a crash
//! could take what is not, and with it every Pairing and Relay Login made
//! since; nor before it has signed once, so hardware that refuses it is found
//! out before anything takes it up.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex as StdMutex, RwLock, Weak},
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use rcgen::{KeyPair, PublicKeyData};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use zeroize::Zeroizing;

use super::{
    fingerprint,
    hardware::{
        BoundedHardwareStore, HardwareCause, HardwareError, HardwareKeyRef, HardwareKeyStore,
        HardwareProbe, LinuxTpmParentSrk, PermanentLossReason, base64_bytes,
    },
    identity_policy::{IdentityPolicy, SoftwareFallbackTier},
    identity_selection::{Creation, Selection},
};
use crate::secret_store::{
    BoundedStore, ItemId, PLATFORM_STORE, SecretStore, StoreUnavailable, Stored,
};
use crate::{
    pairing::IdentityMaterial,
    runtime::{IdentityStoreChoice, protect_current_user_file, replace_private_file},
    signer::{IdentitySigner, Signer, SoftwareSigner},
};

/// The owner-only file in a data directory its Server's identity key is kept
/// in, where it is not kept in the platform credential store.
const KEY_FILE: &str = "server-identity.pk8";
/// The file in a data directory that says where its Server's identity key is
/// kept.
const MARKER_FILE: &str = "server-identity.json";
/// How long a call to the platform credential store, or to the hardware, may
/// take before it counts as unavailable, where nothing says otherwise: long
/// enough for a store that answers at all, and short enough that nothing
/// waits long on an unlock nobody answers, or on a wedged TPM driver.
pub(crate) const IDENTITY_STORE_TIMEOUT: Duration = Duration::from_secs(5);

/// Writes `contents` as the owner-only file at a path, whole or not at all,
/// and for good, as [`replace_private_file`] does: how the key file and the
/// marker are written, which a test swaps for a disk of its own.
type WriteFile = Arc<dyn Fn(&Path, &[u8]) -> Result<()> + Send + Sync>;

/// How a Server keeps its identity key: the platform credential store and
/// hardware it asks, which a new key is kept in, and how long it waits on
/// either.
#[derive(Clone)]
pub(crate) struct IdentityKeeping {
    /// The platform credential store.
    pub(crate) store: Arc<dyn SecretStore>,
    /// The platform's hardware.
    pub(crate) hardware: Arc<dyn HardwareKeyStore>,
    /// Which store a new key is kept in, and what chose it.
    pub(crate) selection: Selection,
    /// The Server's channel, which the store's item is labelled with beside
    /// the Server's data directory, so its user can tell whose item it is.
    pub(crate) channel: String,
    /// How long each call to the store, or to the hardware, may take before
    /// it counts as unavailable.
    pub(crate) store_timeout: Duration,
}

impl IdentityKeeping {
    /// Keeping as this machine's Server of the channel `channel` keeps its
    /// key: in this platform's credential store and hardware, as this build
    /// selects where `chosen`, as `SHAMAN_IDENTITY_STORE` names a store, does
    /// not override it, each call to either bounded by `store_timeout`, and
    /// each signature by the hardware by `sign_timeout`.
    pub(crate) fn for_this_machine(
        channel: &str,
        chosen: Option<IdentityStoreChoice>,
        store_timeout: Duration,
        sign_timeout: Duration,
    ) -> Self {
        Self {
            store: crate::secret_store::platform_secret_store(
                crate::secret_store::SecretNamespace::ServerIdentity,
            ),
            hardware: super::platform_hardware_key_store(super::HardwareSigning {
                sign_timeout,
                ..super::HardwareSigning::default()
            }),
            selection: Selection::for_this_build(chosen),
            channel: channel.to_owned(),
            store_timeout,
        }
    }

    /// Keeping as a debug build does, in the file, with no platform
    /// credential store or hardware to ask.
    #[cfg(test)]
    fn in_file() -> Self {
        Self {
            store: Arc::new(crate::secret_store::NoSecretStore),
            hardware: Arc::new(super::hardware::NoHardwareKeyStore),
            selection: Selection::DebugBuild,
            channel: "debug".to_owned(),
            store_timeout: IDENTITY_STORE_TIMEOUT,
        }
    }
}

/// This Server's identity key: what its Pairings pin, and what it proves
/// itself to a Relay by. It is got from where its marker says it is kept —
/// or made and kept as its [`IdentityKeeping`] says, the first time — at its
/// first use, moved from the file into the store its keeping selects where
/// it is not kept there yet, and held from then on; a use that cannot get
/// it fails, and the next tries again. It is got off the async workers, so
/// a store slow to answer holds up only what needs the key, and one use at
/// a time gets it, the rest waiting for what that use gets.
///
/// What is held is held for one generation of the key: hardware refusing
/// the key for good while it is in use ends the generation, so the next use
/// gets the key afresh and finds out why; and the key can be replaced, or
/// let go of, while the Server runs, each a new generation.
#[derive(Clone)]
pub(crate) struct IdentityKey(Arc<KeptKey>);

/// An identity key, as [`IdentityKey`] keeps it.
struct KeptKey {
    store: BoundedStore,
    hardware: BoundedHardwareStore,
    selection: Selection,
    /// What the store's item is labelled.
    label: String,
    /// What a hardware key is labelled.
    hardware_label: String,
    data_dir: PathBuf,
    file: KeyFile,
    /// Where the marker is.
    marker: PathBuf,
    /// How the key file and the marker are written.
    write_file: WriteFile,
    /// Held by the use getting the key, so the rest wait for what it gets.
    turn: tokio::sync::Mutex<()>,
    /// The key as got off the async workers, held while it is got, made or
    /// replaced: a get begun while one for a use since given up on is still
    /// under way waits for it and takes what it got, rather than making a
    /// key beside it, or getting it, and saying where it is kept, again.
    getting: StdMutex<()>,
    /// What is held of the key, in its generation.
    held: RwLock<Held>,
    /// Why the hardware refused the key for good while it was in use, until
    /// it is replaced or let go of: what the Server's Clients are told.
    refused: watch::Sender<Option<crate::protocol::IdentityKeyProblem>>,
}

/// What [`KeptKey`] holds of its key in one generation.
#[derive(Default)]
struct Held {
    /// Counts each time what is held is let go of or replaced.
    generation: u64,
    /// The key, once got.
    material: Option<IdentityMaterial>,
    /// The key's fingerprint, once known.
    fingerprint: Option<String>,
}

/// How a Server's identity key stands, as its data directory says, read
/// without asking any store or hardware for the key.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct IdentityInspection {
    /// Where the key is kept, if anywhere yet.
    pub(crate) backing: IdentityBacking,
    /// What this machine's user has said of keeping it in software.
    pub(crate) policy: IdentityPolicy,
    /// The generation of what is held of the key.
    pub(crate) generation: u64,
    /// Whether the key is held, got already in this generation.
    pub(crate) held: bool,
}

/// Where a Server's identity key is kept, if anywhere yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum IdentityBacking {
    /// Nowhere: none has been made, or it was let go of.
    None,
    /// In hardware, as `backend` names it.
    Hardware {
        backend: &'static str,
        fingerprint: String,
    },
    /// In software, of the tier `tier`.
    Software {
        tier: SoftwareFallbackTier,
        fingerprint: String,
    },
}

impl IdentityKey {
    /// The identity key of the Server whose data directory is `data_dir`,
    /// kept as a debug build keeps it, in that directory's key file.
    #[cfg(test)]
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self::kept_in(data_dir, IdentityKeeping::in_file())
    }

    /// The identity key of the Server whose data directory is `data_dir`,
    /// kept as `keeping` says.
    pub(crate) fn kept_in(data_dir: &Path, keeping: IdentityKeeping) -> Self {
        Self::written_with(data_dir, keeping, Arc::new(replace_private_file))
    }

    /// The identity key of the Server whose data directory is `data_dir`,
    /// kept as `keeping` says, its key file and marker written by
    /// `write_file`.
    fn written_with(data_dir: &Path, keeping: IdentityKeeping, write_file: WriteFile) -> Self {
        Self(Arc::new(KeptKey {
            store: BoundedStore::new(keeping.store, keeping.store_timeout),
            hardware: BoundedHardwareStore::new(keeping.hardware, keeping.store_timeout),
            selection: keeping.selection,
            label: format!(
                "Shaman Server identity key ({} channel, {})",
                keeping.channel,
                data_dir.display()
            ),
            hardware_label: format!(
                "Shaman Server identity key (hardware-backed, {} channel, {})",
                keeping.channel,
                data_dir.display()
            ),
            data_dir: data_dir.to_owned(),
            file: KeyFile {
                path: data_dir.join(KEY_FILE),
            },
            marker: data_dir.join(MARKER_FILE),
            write_file,
            turn: tokio::sync::Mutex::default(),
            getting: StdMutex::default(),
            held: RwLock::default(),
            refused: watch::Sender::new(None),
        }))
    }

    /// An identity key `signer` signs with, handed in rather than kept: it
    /// is never got from, or kept in, the data directory `data_dir` or any
    /// store.
    #[cfg(test)]
    pub(crate) fn given(data_dir: &Path, signer: IdentitySigner) -> Result<Self> {
        let key = Self::new(data_dir);
        let material = IdentityMaterial::minted(signer)?;
        let mut held = key.0.write_held();
        held.fingerprint = Some(fingerprint(material.public_key()));
        held.material = Some(material);
        drop(held);
        Ok(key)
    }

    /// The key, as the DER SubjectPublicKeyInfo its Pairings pin.
    pub(crate) async fn public_key(&self) -> Result<Vec<u8>> {
        Ok(self.material().await?.public_key().to_vec())
    }

    /// What signs with the key.
    #[cfg(test)]
    pub(crate) async fn signer(&self) -> Result<IdentitySigner> {
        Ok(self.material().await?.signer)
    }

    /// The key's fingerprint, as a Peer's name uses it, where this Server
    /// has a key. It is known without asking the store or the hardware the
    /// key is kept in — from the key once got, from what the marker records,
    /// or from the key file — so it is known while neither answers. A Server
    /// that has yet to make its key has none.
    pub(super) fn fingerprint(&self) -> Result<Option<String>> {
        let kept = &self.0;
        let generation = {
            let held = kept.read_held();
            if let Some(known) = &held.fingerprint {
                return Ok(Some(known.clone()));
            }
            if let Some(material) = &held.material {
                return Ok(Some(fingerprint(material.public_key())));
            }
            held.generation
        };
        let known = match Marker::read(&kept.marker)? {
            Some(marker) => marker.fingerprint().to_owned(),
            None => match kept.file.read()? {
                Some(key) => fingerprint_of(&key)?,
                None => return Ok(None),
            },
        };
        let mut held = kept.write_held();
        if held.generation == generation {
            held.fingerprint = Some(known.clone());
        }
        Ok(Some(known))
    }

    pub(super) async fn material(&self) -> Result<IdentityMaterial> {
        if let Some(material) = self.0.read_held().material.clone() {
            return Ok(material);
        }
        let _turn = self.0.turn.lock().await;
        if let Some(material) = self.0.read_held().material.clone() {
            return Ok(material);
        }
        self.off_workers("get server identity key", |kept| kept.get())
            .await?
    }

    /// What `work` answers of the key, done off the async workers, as what
    /// waits on files, the store or the hardware is: what it Logs goes where
    /// whatever asked for it Logs, and it fails as `what` where it panics.
    async fn off_workers<T: Send + 'static>(
        &self,
        what: &'static str,
        work: impl FnOnce(Arc<KeptKey>) -> T + Send + 'static,
    ) -> Result<T> {
        let kept = Arc::clone(&self.0);
        let log = tracing::dispatcher::get_default(Clone::clone);
        tokio::task::spawn_blocking(move || tracing::dispatcher::with_default(&log, || work(kept)))
            .await
            .context(what)
    }

    /// How the key stands, as the data directory says: read without asking
    /// any store or hardware for it.
    pub(crate) fn inspect(&self) -> Result<IdentityInspection> {
        let kept = &self.0;
        let (generation, held) = {
            let held = kept.read_held();
            (held.generation, held.material.is_some())
        };
        let backing = match Marker::read(&kept.marker)? {
            Some(marker) => marker.backing(),
            None => match kept.file.read()? {
                Some(key) => IdentityBacking::Software {
                    tier: SoftwareFallbackTier::File,
                    fingerprint: fingerprint_of(&key)?,
                },
                None => IdentityBacking::None,
            },
        };
        Ok(IdentityInspection {
            backing,
            policy: IdentityPolicy::read(&kept.data_dir)?,
            generation,
            held,
        })
    }

    /// The generation of what is held of the key.
    #[cfg(test)]
    pub(crate) fn generation(&self) -> u64 {
        self.0.read_held().generation
    }

    /// Replaces the key held with the one `signer` signs with, once it has
    /// signed, starting a new generation: how a key made in place of this
    /// one, its marker already on the disk, is taken up while the Server
    /// runs. Waits for a use getting the key to finish, so it is done off
    /// the async workers.
    #[cfg(test)]
    pub(crate) fn swap(&self, signer: IdentitySigner) -> Result<u64> {
        let kept = &self.0;
        let _getting = kept.getting();
        // The generation is taken, and what was held let go of, before the
        // replacement signs, so no generation is ever had twice: a refusal of
        // the key let go of ends nothing, finding its generation over.
        let (generation, let_go) = {
            let mut held = kept.write_held();
            let generation = held.generation + 1;
            let let_go = std::mem::replace(
                &mut *held,
                Held {
                    generation,
                    ..Held::default()
                },
            );
            (generation, let_go)
        };
        // Dropped outside the lock, as dropping a hardware-backed key waits
        // for its handle to close.
        drop(let_go);
        let material = kept.minted(signer, generation, None)?;
        let mut held = kept.write_held();
        if held.generation == generation {
            held.fingerprint = Some(fingerprint(material.public_key()));
            held.material = Some(material);
        }
        Ok(generation)
    }

    /// Lets go of the key held, starting a new generation, so the next use
    /// gets it afresh from where its marker says it is kept: how a Server
    /// whose identity was reset stops using it. Waits for a use getting the
    /// key to finish, so it is done off the async workers.
    #[cfg(test)]
    pub(crate) fn clear(&self) -> u64 {
        let kept = &self.0;
        let _getting = kept.getting();
        let mut held = kept.write_held();
        let generation = held.generation + 1;
        let let_go = std::mem::replace(
            &mut *held,
            Held {
                generation,
                ..Held::default()
            },
        );
        // Dropped outside the lock, as dropping a hardware-backed key waits
        // for its handle to close.
        drop(held);
        drop(let_go);
        generation
    }
}

/// A key made to replace a Server's identity key, kept where a new key is
/// to be and signed with once, which no marker names yet: until it is taken
/// up, nothing uses it, and the key it replaces stands.
pub(crate) struct Replacement {
    /// The key, with its certificate, as it signed.
    material: IdentityMaterial,
    /// What its marker will say.
    marker: Marker,
    /// The key itself, where it is to be kept in the key file: written there
    /// only as it is taken up, since the file may keep the key it replaces.
    file_key: Option<Zeroizing<Vec<u8>>>,
}

/// What taking up a replacement, or letting go of the key, left behind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Replaced {
    /// The fingerprint of the key replaced, or let go of, where there was
    /// one the marker or the key file recorded.
    pub(crate) old_fingerprint: Option<String>,
    /// The generation of what is held from now on.
    pub(crate) generation: u64,
}

impl IdentityKey {
    /// A key made to replace this one, kept where a replacement goes —
    /// in the one store `SHAMAN_IDENTITY_STORE` names, where it names one;
    /// in the file, as a debug build or one Cargo runs keeps any key; and in
    /// hardware otherwise, whatever the machine's identity policy allows —
    /// and signed with once. Nothing else changes: where it
    /// cannot be made or will not sign, nothing is left of it, and the key
    /// it would replace stands. Done off the async workers.
    pub(crate) async fn make_replacement(&self) -> Result<Replacement> {
        self.off_workers("make a replacement server identity key", |kept| {
            kept.make_replacement()
        })
        .await?
    }

    /// Takes nothing of `replacement` up, deleting what keeps it, as a
    /// replacement given up on is. Done off the async workers.
    pub(crate) async fn discard(&self, replacement: Replacement) {
        let discarded = self
            .off_workers("discard a replacement server identity key", |kept| {
                kept.discard(replacement);
            })
            .await;
        if let Err(left) = discarded {
            tracing::warn!("a replacement server identity key may be left: {left:#}");
        }
    }

    /// Takes `replacement` up in place of this key, starting a new
    /// generation: its marker written for good — where it is to be kept in
    /// the key file, that before, as [`KeptKey::put_in_file`] does — then
    /// what kept the key it replaces
    /// deleted, as far as it can be, the machine's identity policy cleared
    /// of the software it allowed and the notice it dismissed, and the
    /// replacement held. Where its marker cannot be written, the key it
    /// would replace stands, and nothing marks the replacement, which is
    /// deleted. Done off the async workers.
    pub(crate) async fn take_up(&self, replacement: Replacement) -> Result<Replaced> {
        self.off_workers("take up a replacement server identity key", |kept| {
            kept.take_up(replacement)
        })
        .await?
    }

    /// Lets go of this key for good, leaving none until the next use makes
    /// one: any key file and the marker deleted, then what keeps the key the
    /// marker names, as far as it can be; the notice the machine's identity
    /// policy dismissed forgotten, the software it allows kept; and nothing
    /// held, in a new generation. A marker that cannot be read is deleted
    /// all the same. Done off the async workers.
    pub(crate) async fn let_go(&self) -> Result<Replaced> {
        self.off_workers("let go of the server identity key", |kept| kept.let_go())
            .await?
    }

    /// Whether this machine's hardware could keep a key now, as the
    /// hardware is named: a light check, which changes nothing. Done off
    /// the async workers.
    pub(crate) async fn probe_hardware(&self) -> (&'static str, HardwareProbe) {
        let backend = self.0.hardware.backend_name();
        let probed = self
            .off_workers("ask the hardware", |kept| kept.hardware.probe())
            .await
            .unwrap_or_else(|failed| HardwareProbe::Transient(format!("{failed:#}")));
        (backend, probed)
    }

    /// Whether a hardware probe outcome means software fallback is eligible,
    /// matching [`Fallback::of`].
    pub(crate) fn probe_fallback_eligible(probed: &HardwareProbe) -> bool {
        matches!(
            probed,
            HardwareProbe::Unavailable(_)
                | HardwareProbe::FixableBlock(HardwareCause::LinuxTpmPermissionDenied)
        )
    }

    /// Probes the strongest software tier that could keep a new key on this
    /// machine (`System` if the platform credential store answers, otherwise
    /// `File`). Done off the async workers.
    pub(crate) async fn probe_strongest_software_tier(&self) -> SoftwareFallbackTier {
        self.off_workers("probe software identity store", |kept| {
            if kept.store_answers() {
                SoftwareFallbackTier::System
            } else {
                SoftwareFallbackTier::File
            }
        })
        .await
        .unwrap_or(SoftwareFallbackTier::File)
    }

    /// The one store `SHAMAN_IDENTITY_STORE` names a new key be kept in,
    /// where it names one.
    pub(crate) fn chosen_store(&self) -> Option<IdentityStoreChoice> {
        match self.0.selection {
            Selection::Chosen { store, .. } => Some(store),
            _ => None,
        }
    }

    /// Why the hardware refused the key for good while it was in use, as it
    /// stands, moving on as that changes: none, until it does, and none
    /// again once the key is replaced or let go of.
    pub(crate) fn refusals(&self) -> watch::Receiver<Option<crate::protocol::IdentityKeyProblem>> {
        self.0.refused.subscribe()
    }
}

/// A Server's identity key as its redeeming side proves itself by it.
impl crate::pairing::Identity for IdentityKey {
    fn material(
        &self,
    ) -> futures_util::future::BoxFuture<
        '_,
        std::result::Result<IdentityMaterial, crate::pairing::PairingFailure>,
    > {
        Box::pin(async move {
            IdentityKey::material(self)
                .await
                .map_err(super::identity_failure)
        })
    }

    fn fingerprint(&self) -> Result<Option<String>> {
        IdentityKey::fingerprint(self)
    }
}

/// Signs as a hardware-backed key does, and ends the generation of what is
/// held of it where the hardware refuses it for good, so nothing goes on
/// signing with a key that cannot.
struct Watched {
    signer: IdentitySigner,
    generation: u64,
    kept: Weak<KeptKey>,
}

impl Signer for Watched {
    fn public_key(&self) -> Vec<u8> {
        self.signer.public_key().to_vec()
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
        self.signer.sign(message).inspect_err(|refused| {
            if let Some(kept) = self.kept.upgrade()
                && let Some(HardwareError::PermanentRefusal(reason)) = hardware_error(refused)
            {
                kept.refused_for_good(self.generation, *reason);
            }
        })
    }
}

/// The hardware error `error` is, or was caused by, where it is one.
fn hardware_error(error: &anyhow::Error) -> Option<&HardwareError> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<HardwareError>())
}

/// Whether software may keep a new key in place of hardware that could not.
enum Fallback<'a> {
    /// It may, as the machine's identity policy allows: no hardware is
    /// there, as `cause` says, or a TPM refuses this user, which a user
    /// without the rights to fix that may have to live with.
    Eligible(&'a HardwareCause),
    /// The login keychain is to be unlocked first, unless the policy allows
    /// the file, which a headless Mac's user may have to live with.
    UnlockFirst(&'a HardwareCause),
    /// It may not: what stands in the way is for its user to put right, or
    /// passes.
    Never,
}

impl<'a> Fallback<'a> {
    /// Whether software may keep a new key in place of hardware that failed
    /// to as `failed` says.
    fn of(failed: &'a HardwareError) -> Self {
        match failed {
            HardwareError::Unavailable(cause)
            | HardwareError::FixableBlock(cause @ HardwareCause::LinuxTpmPermissionDenied) => {
                Self::Eligible(cause)
            }
            HardwareError::FixableBlock(cause @ HardwareCause::MacosKeychainLocked) => {
                Self::UnlockFirst(cause)
            }
            HardwareError::FixableBlock(_)
            | HardwareError::PermanentRefusal(_)
            | HardwareError::Transient(_) => Self::Never,
        }
    }
}

impl KeptKey {
    /// What is held of the key now.
    fn read_held(&self) -> std::sync::RwLockReadGuard<'_, Held> {
        self.held
            .read()
            .expect("Server identity hold is not poisoned")
    }

    /// What is held of the key, to change it.
    fn write_held(&self) -> std::sync::RwLockWriteGuard<'_, Held> {
        self.held
            .write()
            .expect("Server identity hold is not poisoned")
    }

    /// The turn to get, make or replace the key, once whatever has it is
    /// done.
    fn getting(&self) -> std::sync::MutexGuard<'_, ()> {
        self.getting
            .lock()
            .expect("Server identity lock is not poisoned")
    }

    /// The key, from where it is kept, or made: work that waits on files and
    /// on the store or the hardware, each call to which is bounded, so it is
    /// done off the async workers.
    fn get(self: &Arc<Self>) -> Result<IdentityMaterial> {
        let _getting = self.getting();
        let generation = {
            let held = self.read_held();
            if let Some(material) = &held.material {
                return Ok(material.clone());
            }
            held.generation
        };
        let material = match Marker::read(&self.marker)? {
            Some(marker) => match marker.kept() {
                Kept::Hardware(key_ref) => self.open_in_hardware(&marker, key_ref, generation)?,
                Kept::Software(kept) => {
                    self.kept_in_software(&self.marked_software_key(&marker, kept)?)?
                }
            },
            None => match self.file.read()? {
                Some(key) => self.kept_in_software(&self.unmarked(key)?)?,
                None => self.make(generation)?,
            },
        };
        let mut held = self.write_held();
        // Hardware refusing an earlier generation's key for good, while
        // this one was got, leaves this one to be held.
        if held.generation == generation {
            held.fingerprint = Some(fingerprint(material.public_key()));
            held.material = Some(material.clone());
        }
        Ok(material)
    }

    /// The material of `key`, an existing key software keeps, once it has
    /// signed; where the selection says, the Log warns that it is not
    /// hardware-backed, and how to move it. Nothing asks the hardware whether
    /// it could keep the key instead.
    fn kept_in_software(&self, key: &[u8]) -> Result<IdentityMaterial> {
        let material = self.software(key)?;
        if let Some(warning) = self.selection.software_warning() {
            tracing::warn!("{warning}");
        }
        Ok(material)
    }

    /// Ends the generation `generation` of what is held of the key, the
    /// hardware having refused it for good, as `reason` says, while it was
    /// in use: the next use gets it afresh, and is told why it cannot.
    fn refused_for_good(&self, generation: u64, reason: PermanentLossReason) {
        let mut held = self.write_held();
        if held.generation != generation || held.material.is_none() {
            return;
        }
        let fingerprint = held.fingerprint.take();
        let let_go = std::mem::replace(
            &mut *held,
            Held {
                generation: generation + 1,
                fingerprint,
                material: None,
            },
        );
        // Dropped outside the lock, as dropping a hardware-backed key waits
        // for its handle to close.
        drop(held);
        drop(let_go);
        tracing::error!(
            "Server identity key can no longer be used: {}. Open /serve to start again with a \
             new identity.",
            reason.told()
        );
        let refused = IdentityKeyUnavailable::in_hardware(
            self.hardware.backend_name(),
            &HardwareError::PermanentRefusal(reason),
        );
        self.refused.send_replace(Some(refused.problem()));
    }

    /// A replacement for the key, as [`IdentityKey::make_replacement`]
    /// makes it.
    fn make_replacement(&self) -> Result<Replacement> {
        match self.selection {
            // A debug build, or one Cargo runs, never touches the hardware
            // or the platform credential store, as it never does for a first
            // key.
            Selection::Chosen {
                store: IdentityStoreChoice::File,
                ..
            }
            | Selection::DebugBuild
            | Selection::CargoRun => {
                let key = new_software_key()?;
                let material = self.software(&key)?;
                Ok(Replacement {
                    material,
                    marker: Marker::File {
                        fingerprint: fingerprint_of(&key)?,
                    },
                    file_key: Some(key),
                })
            }
            Selection::Chosen {
                store: IdentityStoreChoice::System,
                ..
            } => {
                let key = new_software_key()?;
                let material = self.software(&key)?;
                let item = self
                    .keep_in_store(&key)
                    .map_err(|refused| IdentityKeyUnavailable::store_alone(&refused))?;
                Ok(Replacement {
                    material,
                    marker: Marker::SystemStore {
                        item,
                        fingerprint: fingerprint_of(&key)?,
                    },
                    file_key: None,
                })
            }
            _ => self.make_replacement_in_hardware(),
        }
    }

    /// A replacement for the key made in hardware, once it has signed: where
    /// the hardware cannot make one, why, and where it made one that will
    /// not sign, nothing is left of it.
    fn make_replacement_in_hardware(&self) -> Result<Replacement> {
        let backend = self.hardware.backend_name();
        let not_made = |failed: &HardwareError| match self.selection {
            Selection::Chosen {
                store: IdentityStoreChoice::Hardware,
                ..
            } => IdentityKeyUnavailable::hardware_alone(backend, failed),
            _ => IdentityKeyUnavailable::not_made_in_hardware(backend, failed),
        };
        let failed = match self.hardware.probe() {
            HardwareProbe::Available => None,
            HardwareProbe::FixableBlock(cause) => Some(HardwareError::FixableBlock(cause)),
            HardwareProbe::Unavailable(cause) => Some(HardwareError::Unavailable(cause)),
            HardwareProbe::Transient(detail) => Some(HardwareError::Transient(anyhow!(detail))),
        };
        if let Some(failed) = failed {
            return Err(not_made(&failed).into());
        }
        let (key_ref, signer) = self
            .hardware
            .create(&self.hardware_label)
            .map_err(|failed| not_made(&failed))?;
        let fingerprint = fingerprint(signer.public_key());
        match IdentityMaterial::minted(signer) {
            Ok(material) => Ok(Replacement {
                material,
                marker: Marker::in_hardware(key_ref, fingerprint),
                file_key: None,
            }),
            Err(refused) => {
                self.delete_kept(&Marker::in_hardware(key_ref, fingerprint), "never used");
                Err(match hardware_error(&refused) {
                    Some(failed) => not_made(failed).into(),
                    None => refused,
                })
            }
        }
    }

    /// Deletes what keeps `replacement`, which nothing takes up.
    fn discard(&self, replacement: Replacement) {
        let Replacement {
            material, marker, ..
        } = replacement;
        // Its handle closed first, so the platform deletes it whole.
        drop(material);
        self.delete_kept(&marker, "never used");
    }

    /// Takes `replacement` up, as [`IdentityKey::take_up`] does.
    fn take_up(self: &Arc<Self>, replacement: Replacement) -> Result<Replaced> {
        let _getting = self.getting();
        let old_marker = Marker::read(&self.marker);
        let old_file = self.file.read().ok().flatten();
        let Replacement {
            material,
            marker,
            file_key,
        } = replacement;
        let mut material = Some(material);
        match &file_key {
            Some(key) => self.put_in_file(key, &marker, &old_marker, old_file.as_deref())?,
            None => self.mark_new_for_good(&marker, || {
                drop(material.take());
                self.delete_kept(&marker, "never used");
            })?,
        }
        let material = material.expect("a replacement marked is held still");
        let old_fingerprint = fingerprint_known(&old_marker, old_file.as_deref());
        let generation = self.let_go_of_held();
        match old_marker {
            Ok(Some(old)) if old != marker => {
                if file_key.is_none()
                    && let Some(key) = &old_file
                    && fingerprint_of(key).ok().as_deref() == Some(old.fingerprint())
                {
                    self.delete_key_file();
                }
                self.delete_kept(&old, "replaced");
            }
            Ok(None) if file_key.is_none() && old_file.is_some() => self.delete_key_file(),
            Ok(_) | Err(_) => {}
        }
        self.forget_policy(|policy| {
            policy.allow_software = None;
            policy.dismissed_software_notice_fingerprint = None;
        });
        let fingerprint = marker.fingerprint().to_owned();
        let held_material = match self.watched(material, generation) {
            Ok(watched) => Some(watched),
            Err(unwatched) => {
                tracing::warn!(
                    "the replacement server identity key is got afresh at its next use: \
                     {unwatched:#}"
                );
                None
            }
        };
        {
            let mut held = self.write_held();
            if held.generation == generation {
                held.fingerprint = Some(fingerprint.clone());
                held.material = held_material;
            }
        }
        self.refused.send_replace(None);
        tracing::info!(
            "Server identity key {fingerprint} is kept in {}, in place of the one before it",
            marker.place()
        );
        Ok(Replaced {
            old_fingerprint,
            generation,
        })
    }

    /// Puts `key`, the replacement `marker` names, in the key file, which
    /// may keep the key it replaces, as `old_marker` and `old_file` say,
    /// never leaving the two half in place. Where the file keeps the key
    /// replaced, the marker naming it is deleted first, so a stop at any
    /// point leaves the file unmarked, holding one key or the other, which
    /// the next load takes up as any key file with no marker is: the
    /// records of what was made under the old key are cleared already. Where
    /// it fails, what was there is put back, so the key replaced stands.
    fn put_in_file(
        &self,
        key: &[u8],
        marker: &Marker,
        old_marker: &Result<Option<Marker>>,
        old_file: Option<&[u8]>,
    ) -> Result<()> {
        let old_in_file = match (old_marker, old_file) {
            (Ok(Some(Marker::File { .. }) | None), Some(old_key)) => Some(old_key),
            _ => None,
        };
        let Some(old_key) = old_in_file else {
            // The file keeps no key a marker relies on: written first, and
            // only once it is on the disk named, as a first key in it is.
            self.keep_in_file(key)?;
            return self.mark_new(marker, || self.delete_key_file()).and_then(
                |marked| match marked {
                    Marked::ForGood => Ok(()),
                    Marked::InPlace => self.mark(marker),
                },
            );
        };
        self.unmark()?;
        let put = self.keep_in_file(key).and_then(|()| self.mark(marker));
        if let Err(failed) = put {
            let restored = self.keep_in_file(old_key).and_then(|()| match old_marker {
                Ok(Some(old)) => self.mark(old),
                _ => Ok(()),
            });
            if let Err(unrestored) = restored {
                tracing::warn!(
                    "the server identity key replaced could not be put back as it was, and is \
                     taken up unmarked, or as the key file then holds, at the next load: \
                     {unrestored:#}"
                );
            }
            return Err(failed);
        }
        Ok(())
    }

    /// Deletes the marker, where there is one.
    fn unmark(&self) -> Result<()> {
        match fs::remove_file(&self.marker) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error)
                .with_context(|| format!("delete server identity marker {:?}", self.marker)),
        }
    }

    /// Lets go of the key, as [`IdentityKey::let_go`] does: the key file
    /// deleted before the marker, so no stop between the two leaves a key
    /// file no marker names, which the next load would take up as the key.
    fn let_go(&self) -> Result<Replaced> {
        let _getting = self.getting();
        let old_marker = Marker::read(&self.marker);
        let old_file = self.file.read().ok().flatten();
        let old_fingerprint = fingerprint_known(&old_marker, old_file.as_deref());
        self.file.delete()?;
        self.unmark()?;
        let generation = self.let_go_of_held();
        if let Ok(Some(old)) = &old_marker {
            self.delete_kept(old, "let go of");
        }
        self.forget_policy(|policy| policy.dismissed_software_notice_fingerprint = None);
        self.refused.send_replace(None);
        tracing::info!("Server identity key is let go of; a new one is made at its next use");
        Ok(Replaced {
            old_fingerprint,
            generation,
        })
    }

    /// Lets go of whatever is held of the key, starting a new generation,
    /// which it answers.
    fn let_go_of_held(&self) -> u64 {
        let mut held = self.write_held();
        let generation = held.generation + 1;
        let let_go = std::mem::replace(
            &mut *held,
            Held {
                generation,
                ..Held::default()
            },
        );
        // Dropped outside the lock, as dropping a hardware-backed key waits
        // for its handle to close.
        drop(held);
        drop(let_go);
        generation
    }

    /// `material`, its signer watched for the hardware refusing it for good
    /// in the generation `generation`.
    fn watched(
        self: &Arc<Self>,
        material: IdentityMaterial,
        generation: u64,
    ) -> Result<IdentityMaterial> {
        Ok(IdentityMaterial {
            signer: IdentitySigner::new(Watched {
                signer: material.signer,
                generation,
                kept: Arc::downgrade(self),
            })?,
            certificate: material.certificate,
        })
    }

    /// Deletes, as far as it can be, what keeps the key `marker` names
    /// outside the data directory — the platform credential store's item,
    /// or the hardware's key — the key being `why`; the Log says what is
    /// left.
    fn delete_kept(&self, marker: &Marker, why: &str) {
        let left = match marker.kept() {
            Kept::Software(SoftwareKept::Store(item)) => self
                .store
                .delete(&item)
                .err()
                .map(|left| format!("{left:#}")),
            Kept::Software(SoftwareKept::File) => None,
            Kept::Hardware(key_ref) => self
                .hardware
                .delete(&key_ref)
                .err()
                .map(|left| format!("{left:#}")),
        };
        if let Some(left) = left {
            tracing::warn!(
                "a server identity key {why} is left in {}: {left}",
                marker.place()
            );
        }
    }

    /// Deletes the key file, or Logs that it is left.
    fn delete_key_file(&self) {
        if let Err(left) = self.file.delete() {
            tracing::warn!("a server identity key file replaced is left: {left:#}");
        }
    }

    /// Changes the machine's identity policy as `change` says, or Logs that
    /// it could not.
    fn forget_policy(&self, change: impl FnOnce(&mut IdentityPolicy)) {
        if let Err(unchanged) = IdentityPolicy::change(&self.data_dir, change) {
            tracing::warn!("could not change this machine's identity policy: {unchanged:#}");
        }
    }

    /// The material of the software key `key`, once it has signed.
    fn software(&self, key: &[u8]) -> Result<IdentityMaterial> {
        let signer = IdentitySigner::new(
            SoftwareSigner::from_pkcs8(key).context("read server identity key")?,
        )?;
        IdentityMaterial::minted(signer)
    }

    /// The material of the key `signer` signs with, as hardware keeps it in
    /// the generation `generation`, once it has signed: where the hardware
    /// refuses it, why, as `backend` names the hardware.
    fn minted(
        self: &Arc<Self>,
        signer: IdentitySigner,
        generation: u64,
        backend: Option<&'static str>,
    ) -> Result<IdentityMaterial> {
        let watched = IdentitySigner::new(Watched {
            signer,
            generation,
            kept: Arc::downgrade(self),
        })?;
        IdentityMaterial::minted(watched).map_err(|refused| {
            match (backend, hardware_error(&refused)) {
                (Some(backend), Some(failed)) => {
                    IdentityKeyUnavailable::in_hardware(backend, failed).into()
                }
                _ => refused,
            }
        })
    }

    /// The key the marker `marker` says hardware keeps, as `key_ref`, once
    /// it has signed and the marker is on the disk again.
    fn open_in_hardware(
        self: &Arc<Self>,
        marker: &Marker,
        key_ref: HardwareKeyRef,
        generation: u64,
    ) -> Result<IdentityMaterial> {
        let backend = key_ref.backend_name();
        let unavailable =
            |failed: &HardwareError| IdentityKeyUnavailable::in_hardware(backend, failed);
        let signer = self
            .hardware
            .open(&key_ref)
            .map_err(|failed| unavailable(&failed))?;
        if fingerprint(signer.public_key()) != marker.fingerprint() {
            return Err(unavailable(&HardwareError::PermanentRefusal(
                PermanentLossReason::FingerprintMismatch,
            ))
            .into());
        }
        let material = self.minted(signer, generation, Some(backend))?;
        // As with a key kept in the platform credential store, the marker
        // may be in place but not on the disk — writing it can fail having
        // put it there — and a crash taking it would leave nothing to say
        // the hardware keeps a key, so the next load would make one anew. So
        // it is written again, for good, before the key is used, and the use
        // fails where it cannot be. A Linux TPM's marker is no exception: it
        // holds the wrapped key itself, which a crash would take with it.
        self.mark(marker)?;
        tracing::info!(
            "Server identity key is kept in the {backend}, hardware-backed, as its marker records"
        );
        Ok(material)
    }

    /// The PKCS#8 private key the marker `marker` says software keeps, as
    /// `kept`, got from there and checked against the fingerprint it
    /// records; one the key file keeps is moved into the platform credential
    /// store where the selection says.
    fn marked_software_key(
        &self,
        marker: &Marker,
        kept: SoftwareKept,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let key = match kept {
            SoftwareKept::Store(item) => match self.store.get(&item) {
                Ok(Stored::Found(key)) => key,
                Ok(Stored::NoSuchItem) => {
                    return Err(IdentityKeyUnavailable::item_gone(item).into());
                }
                Err(unavailable) => {
                    return Err(IdentityKeyUnavailable::unanswered(&unavailable).into());
                }
            },
            SoftwareKept::File => Zeroizing::new(
                self.file
                    .read()?
                    .ok_or_else(|| IdentityKeyUnavailable::file_gone(&self.file.path))?,
            ),
        };
        let place = marker.place();
        if fingerprint_of(&key)? != marker.fingerprint() {
            return Err(IdentityKeyUnavailable::not_its_key(
                &place,
                marker.fingerprint(),
                &self.marker,
            )
            .into());
        }
        match kept {
            SoftwareKept::Store(_) => {
                // The marker may be in place but not on the disk — writing it
                // can fail having put it there — and a crash taking it would
                // leave nothing to say the store keeps a key, so the next
                // load would make one anew. So it is written again, for good,
                // before the key is used, and the use fails where it cannot
                // be. A marker saying the file keeps the key needs no such
                // writing: it is written only once the file is on the disk,
                // so a crash taking it leaves the file, which keeps the key.
                self.mark(marker)?;
                tracing::info!("Server identity key is kept in {place}, as its marker records");
                self.delete_file_left(&key);
            }
            SoftwareKept::File => self.move_from_file(&key, marker.fingerprint().to_owned()),
        }
        Ok(key)
    }

    /// The key `key` a key file the data directory already keeps, where no
    /// marker says where it is kept: marked as kept there, and moved on from
    /// there as any key the file keeps is.
    fn unmarked(&self, key: Vec<u8>) -> Result<Zeroizing<Vec<u8>>> {
        let key = Zeroizing::new(key);
        let fingerprint = fingerprint_of(&key)?;
        // The file may be in place but not on the disk, as making a key in it
        // can leave it, so it is written again, for good, before a marker
        // says it keeps the key.
        self.keep_in_file(&key)?;
        self.mark(&Marker::File {
            fingerprint: fingerprint.clone(),
        })?;
        self.move_from_file(&key, fingerprint);
        Ok(key)
    }

    /// Moves `key`, whose fingerprint is `fingerprint`, which the key file
    /// keeps and the marker says so, into the platform credential store,
    /// where the selection says a key is kept there, the machine's identity
    /// policy has not allowed the file, and the store takes it. Where it is
    /// not moved, it stays in the file and is got from there, and the Log
    /// says why.
    fn move_from_file(&self, key: &[u8], fingerprint: String) {
        if !self.selection.moves_file_into_store() {
            tracing::info!(
                "Server identity key is kept in an owner-only file in the data directory: {}",
                self.selection.why_for_key_file()
            );
            return;
        }
        match IdentityPolicy::read(&self.data_dir) {
            Ok(policy) if policy.allow_software == Some(SoftwareFallbackTier::File) => {
                tracing::info!(
                    "Server identity key is kept in an owner-only file in the data directory: \
                     this machine's identity policy allows the file"
                );
            }
            Ok(_) => {
                if let Err(refused) = self.move_into_store(key, fingerprint) {
                    tracing::warn!(
                        "Server identity key is kept in an owner-only file in the data \
                         directory, as it could not be moved into {PLATFORM_STORE}: {refused:#}"
                    );
                }
            }
            Err(unread) => tracing::warn!(
                "Server identity key is kept in an owner-only file in the data directory, as \
                 this machine's identity policy, which may allow the file, could not be read: \
                 {unread:#}"
            ),
        }
    }

    /// Moves `key`, whose fingerprint is `fingerprint`, out of the key file
    /// into the platform credential store, as it is: kept there as a new
    /// item and read back, the marker made to name that item, and only once
    /// that marker is on the disk the file deleted. However far a move gets
    /// before it stops — the Server stopping, or the machine — the key
    /// still loads. Until the marker names the item, the file keeps the key
    /// and the marker says so, and the next move keeps the key as a new
    /// item again: one a move stopped before its marker leaves holds the
    /// key, labelled as this Server's, but no marker names it, as only a new
    /// item can be sure of being no item a marker names, in this data
    /// directory or a copy of it. Once the marker names the item, the key is
    /// got from there, and a file still left is deleted then.
    fn move_into_store(&self, key: &[u8], fingerprint: String) -> Result<()> {
        let item = self.keep_in_store(key)?;
        let marked = self.mark_new(&Marker::SystemStore { item, fingerprint }, || {
            self.delete_unmarked_item(item);
        })?;
        tracing::info!(
            "Server identity key is moved from an owner-only file in the data directory into \
             {PLATFORM_STORE}, as the item {item}: {}",
            self.selection.why_for_key_file()
        );
        let deleted = match marked {
            Marked::ForGood => self.file.delete(),
            Marked::InPlace => Err(anyhow!(
                "the marker naming its item may not be on the disk yet"
            )),
        };
        if let Err(left) = deleted {
            moved_file_left(&left);
        }
        Ok(())
    }

    /// Deletes the key file where it keeps `key`, which the platform
    /// credential store keeps as the item the marker, on the disk, names:
    /// the file a move into the store stopped before deleting. A file
    /// keeping another key is no file a move left, and is left as it is.
    /// The key is got all the same, so what stands in the way is Logged, and
    /// the next load tries again.
    fn delete_file_left(&self, key: &[u8]) {
        let deleted = match self.file.read() {
            Ok(None) => return,
            Ok(Some(left)) if left == key => self.file.delete(),
            Ok(Some(_)) => {
                tracing::warn!(
                    "{} keeps a key other than this server's identity key, and is left as it is",
                    self.file.path.display()
                );
                return;
            }
            Err(unread) => Err(unread),
        };
        match deleted {
            Ok(()) => tracing::info!(
                "the owner-only file in the data directory the server identity key was moved out \
                 of is deleted"
            ),
            Err(left) => moved_file_left(&left),
        }
    }

    /// A new key, kept where the selection says, and marked as kept there.
    /// No use gets it until the marker is on the disk, and, where the file
    /// keeps it, the file before the marker, nor until it has signed; a use
    /// for which any of these cannot be fails, leaving whatever a marker may
    /// name.
    fn make(self: &Arc<Self>, generation: u64) -> Result<IdentityMaterial> {
        match self.selection.creation() {
            Creation::Only(IdentityStoreChoice::File) => {
                let key = new_software_key()?;
                self.make_in_file(&key)?;
                let why = self.selection.why();
                if self.selection.chose_software() {
                    tracing::warn!(
                        "Server identity key is made and kept in an owner-only file in the data \
                         directory, not hardware-backed: {why}"
                    );
                } else {
                    tracing::info!(
                        "Server identity key is made and kept in an owner-only file in the data \
                         directory: {why}"
                    );
                }
                self.software(&key)
            }
            Creation::Only(IdentityStoreChoice::System) => {
                let key = new_software_key()?;
                let item = match self.make_in_store(&key)? {
                    Ok(item) => item,
                    Err(refused) => {
                        return Err(IdentityKeyUnavailable::store_alone(&refused).into());
                    }
                };
                tracing::warn!(
                    "Server identity key is made and kept in {PLATFORM_STORE}, as the item \
                     {item}, not hardware-backed: {}",
                    self.selection.why()
                );
                self.software(&key)
            }
            Creation::Only(IdentityStoreChoice::Hardware) => match self.try_hardware(generation)? {
                Ok(material) => Ok(material),
                Err(failed) => Err(IdentityKeyUnavailable::hardware_alone(
                    self.hardware.backend_name(),
                    &failed,
                )
                .into()),
            },
            Creation::HardwareFirst => self.make_hardware_first(generation),
        }
    }

    /// A new key made in hardware, or else in the one tier of software the
    /// machine's identity policy allows: never silently in software, and
    /// never in the file where the policy allows the platform credential
    /// store. Software is considered only where no hardware is there, or a
    /// TPM refuses this user; whatever else stands in the way is for its
    /// user to put right. Where the login keychain a Secure Enclave key's
    /// blob is kept in is locked, unlocking it is what its user is told to
    /// do, unless the policy allows the file.
    fn make_hardware_first(self: &Arc<Self>, generation: u64) -> Result<IdentityMaterial> {
        let backend = self.hardware.backend_name();
        let failed = match self.try_hardware(generation)? {
            Ok(material) => return Ok(material),
            Err(failed) => failed,
        };
        let (cause, unlock_first) = match Fallback::of(&failed) {
            Fallback::Eligible(cause) => (cause, false),
            Fallback::UnlockFirst(cause) => (cause, true),
            Fallback::Never => {
                return Err(IdentityKeyUnavailable::not_made_in_hardware(backend, &failed).into());
            }
        };
        let policy = IdentityPolicy::read(&self.data_dir)?;
        if unlock_first && policy.allow_software != Some(SoftwareFallbackTier::File) {
            return Err(IdentityKeyUnavailable::unlock_first(backend, cause).into());
        }
        match policy.allow_software {
            None => {
                let strongest = if self.store_answers() {
                    SoftwareFallbackTier::System
                } else {
                    SoftwareFallbackTier::File
                };
                Err(IdentityKeyUnavailable::fallback_eligible(backend, cause, strongest).into())
            }
            Some(SoftwareFallbackTier::System) => {
                let key = new_software_key()?;
                let item = match self.make_in_store(&key)? {
                    Ok(item) => item,
                    Err(refused) => {
                        return Err(IdentityKeyUnavailable::store_refused_fallback(
                            backend, cause, &refused,
                        )
                        .into());
                    }
                };
                tracing::warn!(
                    "Server identity key is made and kept in {PLATFORM_STORE}, as the item \
                     {item}, not hardware-backed, as this machine's identity policy allows where \
                     {}",
                    cause.told()
                );
                self.software(&key)
            }
            Some(SoftwareFallbackTier::File) => {
                let key = new_software_key()?;
                self.make_in_file(&key)?;
                tracing::warn!(
                    "Server identity key is made and kept in an owner-only file in the data \
                     directory, not hardware-backed, as this machine's identity policy allows \
                     where {}",
                    cause.told()
                );
                self.software(&key)
            }
        }
    }

    /// Whether the platform credential store answers at all: asked for an
    /// item nobody keeps, which changes nothing.
    fn store_answers(&self) -> bool {
        self.store.get(&ItemId::random()).is_ok()
    }

    /// A new key made in hardware, as [`Self::make_in_hardware`] makes it,
    /// where a probe finds the hardware able to: where it is not, or could
    /// not make it, why.
    fn try_hardware(
        self: &Arc<Self>,
        generation: u64,
    ) -> Result<Result<IdentityMaterial, HardwareError>> {
        Ok(Err(match self.hardware.probe() {
            HardwareProbe::Available => return self.make_in_hardware(generation),
            HardwareProbe::FixableBlock(cause) => HardwareError::FixableBlock(cause),
            HardwareProbe::Unavailable(cause) => HardwareError::Unavailable(cause),
            HardwareProbe::Transient(detail) => HardwareError::Transient(anyhow!(detail)),
        }))
    }

    /// A new key made in hardware, once it has signed and the marker naming
    /// it is on the disk: where the hardware could not make it, why, and
    /// where it made one that cannot be used, nothing is left of it that no
    /// marker names, its handle closed before it is deleted.
    fn make_in_hardware(
        self: &Arc<Self>,
        generation: u64,
    ) -> Result<Result<IdentityMaterial, HardwareError>> {
        let backend = self.hardware.backend_name();
        let (key_ref, signer) = match self.hardware.create(&self.hardware_label) {
            Ok(made) => made,
            Err(failed) => return Ok(Err(failed)),
        };
        let fingerprint = fingerprint(signer.public_key());
        let delete_unmarked = || match self.hardware.delete(&key_ref) {
            Ok(()) => {}
            Err(left) => {
                tracing::warn!("an identity key never used is left in the {backend}: {left:#}")
            }
        };
        // Minting takes the signer, and drops it, closing the key's handle,
        // before it answers.
        let material = match self.minted(signer, generation, None) {
            Ok(material) => material,
            Err(refused) => {
                delete_unmarked();
                return Err(match hardware_error(&refused) {
                    Some(failed) => {
                        IdentityKeyUnavailable::not_made_in_hardware(backend, failed).into()
                    }
                    None => refused,
                });
            }
        };
        let marker = Marker::in_hardware(key_ref.clone(), fingerprint);
        let mut material = Some(material);
        self.mark_new_for_good(&marker, || {
            // Its handle closed first, so the platform deletes it whole.
            drop(material.take());
            delete_unmarked();
        })?;
        let material = material.expect("a key marked is held still");
        tracing::info!(
            "Server identity key is made and kept in the {backend}, hardware-backed: {}",
            self.selection.why()
        );
        Ok(Ok(material))
    }

    /// Keeps the new key `key` in the platform credential store, marked as
    /// kept there: the item it is kept as, or where the store could not take
    /// it, why, nothing left in it.
    fn make_in_store(&self, key: &[u8]) -> Result<Result<ItemId, StoreUnavailable>> {
        let fingerprint = fingerprint_of(key)?;
        let item = match self.keep_in_store(key) {
            Ok(item) => item,
            Err(refused) => return Ok(Err(refused)),
        };
        self.mark_new_for_good(&Marker::SystemStore { item, fingerprint }, || {
            self.delete_unmarked_item(item);
        })?;
        Ok(Ok(item))
    }

    /// Keeps the new key `key` in the key file, and only once that is on the
    /// disk, marks it as kept there.
    fn make_in_file(&self, key: &[u8]) -> Result<()> {
        self.keep_in_file(key)?;
        self.mark(&Marker::File {
            fingerprint: fingerprint_of(key)?,
        })
    }

    /// Marks a key just made, and kept outside the marker, as `marker`
    /// says, and says how the marker stands. Where the marker cannot be
    /// written, nothing gets the key from where it is kept, so
    /// `delete_unmarked` takes it out again rather than leaving it behind at
    /// each failure — unless a marker names it all the same, or may: the
    /// writing can fail after it put the marker in place, and a marker must
    /// never outlive the key it names. A Server stopping before the marker is
    /// written leaves the one key, which no marker names.
    fn mark_new(&self, marker: &Marker, delete_unmarked: impl FnOnce()) -> Result<Marked> {
        let Err(error) = self.mark(marker) else {
            return Ok(Marked::ForGood);
        };
        match MarkingLeft::after(Marker::read(&self.marker), marker) {
            MarkingLeft::Marked => {
                tracing::warn!(
                    "Server identity marker naming {} is in place, though writing it failed: \
                     {error:#}",
                    marker.place()
                );
                Ok(Marked::InPlace)
            }
            MarkingLeft::Unmarked => {
                delete_unmarked();
                Err(error)
            }
            MarkingLeft::Unknown => Err(error),
        }
    }

    /// Marks a key just made as `marker` says, as [`Self::mark_new`] does,
    /// and writes a marker left in place but perhaps not on the disk again,
    /// for good, before the key is used; where it cannot be, the use fails,
    /// and the next gets the key the marker in place names.
    fn mark_new_for_good(&self, marker: &Marker, delete_unmarked: impl FnOnce()) -> Result<()> {
        if self.mark_new(marker, delete_unmarked)? == Marked::InPlace {
            self.mark(marker)?;
        }
        Ok(())
    }

    /// Takes the item `item`, which no marker names, out of the platform
    /// credential store, or Logs that it is left.
    fn delete_unmarked_item(&self, item: ItemId) {
        if let Err(left) = self.store.delete(&item) {
            tracing::warn!(
                "an identity key never used is left in {PLATFORM_STORE}, as the item \
                 {item}: {left:#}"
            );
        }
    }

    /// Keeps `key` in the key file, replacing what was there whole or not at
    /// all, and for good.
    fn keep_in_file(&self, key: &[u8]) -> Result<()> {
        (self.write_file)(&self.file.path, key)
            .with_context(|| format!("publish server identity {:?}", self.file.path))
    }

    /// Stores `marker`, replacing what was there whole or not at all,
    /// owner-only, and for good.
    fn mark(&self, marker: &Marker) -> Result<()> {
        let mut encoded = serde_json::to_vec(marker).context("encode server identity marker")?;
        encoded.push(b'\n');
        (self.write_file)(&self.marker, &encoded)
            .with_context(|| format!("write server identity marker {:?}", self.marker))
    }

    /// Keeps `key` in the platform credential store as a new item, and reads
    /// it back to be sure the store gives it up: the item, or why the store
    /// is no place for the key. An item that does not read back as the key
    /// is taken out again, as no marker names it.
    fn keep_in_store(&self, key: &[u8]) -> Result<ItemId, StoreUnavailable> {
        let item = ItemId::random();
        self.store.put(&item, &self.label, key)?;
        let refused = match self.store.get(&item) {
            Ok(Stored::Found(kept)) if kept.as_slice() == key => return Ok(item),
            Ok(Stored::Found(_)) => anyhow!("it gave back another key than it was given").into(),
            Ok(Stored::NoSuchItem) => anyhow!("it kept nothing of what it was given").into(),
            Err(unanswered) => unanswered,
        };
        if let Err(left) = self.store.delete(&item) {
            tracing::warn!(
                "an item the identity key was put in, which no marker names, is left in \
                 {PLATFORM_STORE}, as the item {item}: {left:#}"
            );
        }
        Err(refused)
    }
}

/// The fingerprint of the key `marker` records, or, where it records none,
/// of the key `file` keeps, where either is known.
fn fingerprint_known(marker: &Result<Option<Marker>>, file: Option<&[u8]>) -> Option<String> {
    match marker {
        Ok(Some(marker)) => Some(marker.fingerprint().to_owned()),
        Ok(None) => file.and_then(|key| fingerprint_of(key).ok()),
        Err(_) => None,
    }
}

/// A new PKCS#8 software key.
fn new_software_key() -> Result<Zeroizing<Vec<u8>>> {
    Ok(Zeroizing::new(
        KeyPair::generate()
            .context("generate server identity")?
            .serialize_der(),
    ))
}

/// The fingerprint of the PKCS#8 private key `key`, as a Peer's name uses
/// it.
fn fingerprint_of(key: &[u8]) -> Result<String> {
    let key = KeyPair::try_from(key).context("read server identity key")?;
    Ok(fingerprint(&key.subject_public_key_info()))
}

/// What a data directory's marker says of its Server's identity key: where
/// it is kept, and its fingerprint, as a Peer's name uses it.
#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kept_in", rename_all = "snake_case", deny_unknown_fields)]
enum Marker {
    /// In the platform credential store, as the item `item`.
    SystemStore { item: ItemId, fingerprint: String },
    /// In the key file beside the marker.
    File { fingerprint: String },
    /// In this Mac's Secure Enclave, its blob in the login keychain as the
    /// item `item`.
    MacosSecureEnclave { item: ItemId, fingerprint: String },
    /// In this PC's TPM, as the CNG key named for `item`.
    WindowsTpm { item: ItemId, fingerprint: String },
    /// Wrapped by this machine's TPM, its blobs kept here.
    LinuxTpm {
        parent_srk: LinuxTpmParentSrk,
        #[serde(with = "base64_bytes")]
        private_blob: Vec<u8>,
        #[serde(with = "base64_bytes")]
        public_blob: Vec<u8>,
        fingerprint: String,
    },
}

impl Marker {
    /// The marker of a key hardware keeps as `key_ref`, whose fingerprint
    /// is `fingerprint`.
    fn in_hardware(key_ref: HardwareKeyRef, fingerprint: String) -> Self {
        match key_ref {
            HardwareKeyRef::MacosSecureEnclave { item } => {
                Self::MacosSecureEnclave { item, fingerprint }
            }
            HardwareKeyRef::WindowsTpm { item } => Self::WindowsTpm { item, fingerprint },
            HardwareKeyRef::LinuxTpm {
                parent_srk,
                private_blob,
                public_blob,
            } => Self::LinuxTpm {
                parent_srk,
                private_blob,
                public_blob,
                fingerprint,
            },
        }
    }

    /// Where it says the key is kept: in software, or as what hardware
    /// keeps it as.
    fn kept(&self) -> Kept {
        match self {
            Self::SystemStore { item, .. } => Kept::Software(SoftwareKept::Store(*item)),
            Self::File { .. } => Kept::Software(SoftwareKept::File),
            Self::MacosSecureEnclave { item, .. } => {
                Kept::Hardware(HardwareKeyRef::MacosSecureEnclave { item: *item })
            }
            Self::WindowsTpm { item, .. } => {
                Kept::Hardware(HardwareKeyRef::WindowsTpm { item: *item })
            }
            Self::LinuxTpm {
                parent_srk,
                private_blob,
                public_blob,
                ..
            } => Kept::Hardware(HardwareKeyRef::LinuxTpm {
                parent_srk: *parent_srk,
                private_blob: private_blob.clone(),
                public_blob: public_blob.clone(),
            }),
        }
    }

    fn fingerprint(&self) -> &str {
        match self {
            Self::SystemStore { fingerprint, .. }
            | Self::File { fingerprint }
            | Self::MacosSecureEnclave { fingerprint, .. }
            | Self::WindowsTpm { fingerprint, .. }
            | Self::LinuxTpm { fingerprint, .. } => fingerprint,
        }
    }

    /// Where it says the key is kept, by tier.
    fn backing(&self) -> IdentityBacking {
        let fingerprint = self.fingerprint().to_owned();
        match self.kept() {
            Kept::Software(SoftwareKept::Store(_)) => IdentityBacking::Software {
                tier: SoftwareFallbackTier::System,
                fingerprint,
            },
            Kept::Software(SoftwareKept::File) => IdentityBacking::Software {
                tier: SoftwareFallbackTier::File,
                fingerprint,
            },
            Kept::Hardware(key_ref) => IdentityBacking::Hardware {
                backend: key_ref.backend_name(),
                fingerprint,
            },
        }
    }

    /// Where it says the key is kept, as the Log and its user are told.
    fn place(&self) -> String {
        match (self, self.kept()) {
            (_, Kept::Software(SoftwareKept::Store(item))) => {
                format!("{PLATFORM_STORE}, as the item {item}")
            }
            (_, Kept::Software(SoftwareKept::File)) => {
                "an owner-only file in the data directory".to_owned()
            }
            (
                Self::MacosSecureEnclave { item, .. } | Self::WindowsTpm { item, .. },
                Kept::Hardware(key_ref),
            ) => {
                format!("the {}, as the item {item}", key_ref.backend_name())
            }
            (_, Kept::Hardware(key_ref)) => format!("the {}", key_ref.backend_name()),
        }
    }

    /// The marker at `path`, where there is one. One there that cannot be
    /// read fails, and is never taken for none.
    fn read(path: &Path) -> Result<Option<Self>> {
        match fs::read(path) {
            Ok(marker) => {
                protect_current_user_file(path)?;
                serde_json::from_slice(&marker)
                    .map(Some)
                    .with_context(|| format!("read server identity marker {path:?}"))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => {
                Err(error).with_context(|| format!("read server identity marker {path:?}"))
            }
        }
    }
}

/// Where a marker says a key is kept.
enum Kept {
    Software(SoftwareKept),
    /// In hardware, as it keeps it.
    Hardware(HardwareKeyRef),
}

/// Where a marker says software keeps a key.
enum SoftwareKept {
    /// In the platform credential store, as the item.
    Store(ItemId),
    /// In the key file beside the marker.
    File,
}

/// How the marker naming a new key stands, once marking it is done.
#[derive(Debug, PartialEq, Eq)]
enum Marked {
    /// Written, and on the disk.
    ForGood,
    /// In place, though writing it failed after it put it there, so it may
    /// not be on the disk yet.
    InPlace,
}

/// What writing the marker naming a new key left in place, where the
/// writing failed: it puts the marker in place whole or not at all, but can
/// fail after it has.
#[derive(Debug, PartialEq, Eq)]
enum MarkingLeft {
    /// The marker naming the key.
    Marked,
    /// No marker naming the key.
    Unmarked,
    /// A marker that cannot be read, which may name it.
    Unknown,
}

impl MarkingLeft {
    /// What is in place, as the marker reads afterwards — `read` — for the
    /// marker `written` that was being written.
    fn after(read: Result<Option<Marker>>, written: &Marker) -> Self {
        match read {
            Ok(Some(marker)) if marker == *written => Self::Marked,
            Ok(_) => Self::Unmarked,
            Err(_) => Self::Unknown,
        }
    }
}

/// Logs that the key file the key was moved out of is left, as `why` says,
/// for the next load that gets the key to delete.
fn moved_file_left(why: &anyhow::Error) {
    tracing::warn!(
        "the owner-only file in the data directory the server identity key was moved out of is \
         left, and is deleted at its next load: {why:#}"
    );
}

/// The owner-only file in a data directory an identity key is kept in,
/// where its marker says so.
struct KeyFile {
    path: PathBuf,
}

impl KeyFile {
    /// The key the file keeps, where there is one.
    fn read(&self) -> Result<Option<Vec<u8>>> {
        match fs::read(&self.path) {
            Ok(key) => {
                protect_current_user_file(&self.path)?;
                Ok(Some(key))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => {
                Err(error).with_context(|| format!("read server identity {:?}", self.path))
            }
        }
    }

    /// Deletes the file, where there is one.
    fn delete(&self) -> Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(error).with_context(|| format!("delete server identity {:?}", self.path))
            }
        }
    }
}

/// What can be done about an identity key that could not be got or made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IdentityProblemDisposition {
    /// No hardware can keep a new key, and its user may allow software to,
    /// of which `strongest_software_tier` is the strongest that would.
    FallbackEligible {
        strongest_software_tier: SoftwareFallbackTier,
    },
    /// The login keychain a Secure Enclave key's blob is kept in is to be
    /// unlocked.
    FixableUnlock,
    /// The key is gone for good, or refused for good: only a new identity
    /// puts it right.
    ConfirmedPermanentLoss,
    /// Something its user can put right stands in the way, and the key may
    /// yet be got: nothing is to be given up for it.
    RemediationOnly,
}

/// Why this server's identity key could not be got from where its marker
/// says it is kept, or made, worded for its user, who can put it right.
/// Whatever stood in the way, no key was made in its place, and the next use
/// of the key tries again.
#[derive(Debug)]
pub(crate) struct IdentityKeyUnavailable {
    disposition: IdentityProblemDisposition,
    hardware_backend: Option<&'static str>,
    cause: String,
    remediation: Option<String>,
}

/// What a user can do about a platform credential store that does not
/// answer.
#[cfg(target_os = "macos")]
const UNANSWERED_HINT: &str = "Unlock the login keychain, by logging in at this Mac or with \
                               `security unlock-keychain`, and try again.";
#[cfg(target_os = "linux")]
const UNANSWERED_HINT: &str = "Unlock the keyring, as logging in at this machine's desktop does, \
                               and try again.";
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const UNANSWERED_HINT: &str = "Try again once it answers.";

/// What a platform credential store that answers it keeps no item a marker
/// names has told, and what a user can do before giving the key up for
/// lost. The Secret Service cannot tell an item it keeps nowhere from one
/// a keyring database it has closed keeps, which it shows nobody. A Mac
/// whose login keychain was made anew after a password reset keeps the old
/// one, item and all, under another name.
#[cfg(target_os = "linux")]
const ITEM_GONE: &str = "which it does not find";
#[cfg(target_os = "linux")]
const ITEM_GONE_HINT: &str = "A keyring database or collection holding it may be closed or \
                              locked: open or unlock it, and try again. Otherwise restore the item";
#[cfg(not(target_os = "linux"))]
const ITEM_GONE: &str = "which it no longer keeps";
#[cfg(target_os = "macos")]
const ITEM_GONE_HINT: &str = "Restore the item to the login keychain (a password reset can leave \
                              the old one in ~/Library/Keychains as login_renamed_1 or similar)";
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const ITEM_GONE_HINT: &str = "Restore the item";

/// How the identity key's user is told it ended every pairing and relay
/// login, where it is given up for a new one.
const NEW_IDENTITY: &str = "start again with a new identity, ending this server's pairings and \
                            relay logins, with `shaman server identity reset --yes`";

/// What the user of hardware that failed as `failed` says can do about it.
fn hardware_remediation(failed: &HardwareError) -> String {
    match failed {
        HardwareError::Unavailable(cause) | HardwareError::FixableBlock(cause) => {
            cause.remediation().to_owned()
        }
        HardwareError::PermanentRefusal(_) | HardwareError::Transient(_) => {
            "Try again shortly.".to_owned()
        }
    }
}

impl IdentityKeyUnavailable {
    fn new(
        disposition: IdentityProblemDisposition,
        hardware_backend: Option<&'static str>,
        cause: String,
        remediation: Option<String>,
    ) -> Self {
        Self {
            disposition,
            hardware_backend,
            cause,
            remediation,
        }
    }

    /// The platform credential store did not answer, as `unanswered` says.
    fn unanswered(unanswered: &StoreUnavailable) -> Self {
        Self::new(
            IdentityProblemDisposition::RemediationOnly,
            None,
            format!(
                "this server's identity key is kept in the platform credential store, \
                 {PLATFORM_STORE}, which did not answer ({unanswered:#}); no new key was made in \
                 its place."
            ),
            Some(UNANSWERED_HINT.to_owned()),
        )
    }

    /// The platform credential store keeps nothing as the item `item`, which
    /// the marker at `marker` names.
    fn item_gone(item: ItemId) -> Self {
        Self::new(
            IdentityProblemDisposition::RemediationOnly,
            None,
            format!(
                "this server's identity key is kept in the platform credential store, \
                 {PLATFORM_STORE}, as the item {item}, {ITEM_GONE}; no new key was made in its \
                 place."
            ),
            Some(format!("{ITEM_GONE_HINT}, or {NEW_IDENTITY}.")),
        )
    }

    /// The key file at `file`, which the marker names, is gone.
    fn file_gone(file: &Path) -> Self {
        Self::new(
            IdentityProblemDisposition::RemediationOnly,
            None,
            format!(
                "this server's identity key is kept in {}, which is gone; no new key was made in \
                 its place.",
                file.display()
            ),
            Some(format!("Restore the file, or {NEW_IDENTITY}.")),
        )
    }

    /// The key kept in `place` is not the one the marker at `marker`
    /// records, by its `fingerprint`.
    fn not_its_key(place: &str, fingerprint: &str, marker: &Path) -> Self {
        Self::new(
            IdentityProblemDisposition::ConfirmedPermanentLoss,
            None,
            format!(
                "the key kept in {place} is not this server's identity key, {fingerprint}, as {} \
                 records it; no new key was made in its place.",
                marker.display()
            ),
            Some(format!("{}.", capitalised(NEW_IDENTITY))),
        )
    }

    /// The `backend` the marker at `marker` says keeps the key could not
    /// give it up, as `failed` says.
    fn in_hardware(backend: &'static str, failed: &HardwareError) -> Self {
        let kept = format!("this server's identity key is kept in the {backend}, hardware-backed");
        let not_made = "no new key was made in its place.";
        let (disposition, cause, remediation) = match failed {
            HardwareError::Unavailable(cause) => (
                IdentityProblemDisposition::RemediationOnly,
                format!("{kept}, but {}; {not_made}", cause.told()),
                hardware_remediation(failed),
            ),
            HardwareError::FixableBlock(cause) => (
                if *cause == HardwareCause::MacosKeychainLocked {
                    IdentityProblemDisposition::FixableUnlock
                } else {
                    IdentityProblemDisposition::RemediationOnly
                },
                format!("{kept}, but {}; {not_made}", cause.told()),
                hardware_remediation(failed),
            ),
            HardwareError::PermanentRefusal(reason) => (
                IdentityProblemDisposition::ConfirmedPermanentLoss,
                format!("{kept}, but {}; {not_made}", reason.told()),
                format!("{}.", capitalised(NEW_IDENTITY)),
            ),
            HardwareError::Transient(error) => (
                IdentityProblemDisposition::RemediationOnly,
                format!("{kept}, which failed ({error:#}); {not_made}"),
                hardware_remediation(failed),
            ),
        };
        Self::new(disposition, Some(backend), cause, Some(remediation))
    }

    /// The `backend` could not make a new key, as `failed` says, and no
    /// software is to keep one in its place: what stands in the way is for
    /// its user to put right, or passes.
    fn not_made_in_hardware(backend: &'static str, failed: &HardwareError) -> Self {
        Self::new(
            IdentityProblemDisposition::RemediationOnly,
            Some(backend),
            format!(
                "no new identity key could be made for this server in the {backend}: {failed}."
            ),
            Some(hardware_remediation(failed)),
        )
    }

    /// The `backend` could not make a new key, as `failed` says, and
    /// `SHAMAN_IDENTITY_STORE=hardware` names it alone.
    fn hardware_alone(backend: &'static str, failed: &HardwareError) -> Self {
        Self::new(
            IdentityProblemDisposition::RemediationOnly,
            Some(backend),
            format!(
                "no new identity key could be made for this server in the {backend}, which \
                 SHAMAN_IDENTITY_STORE=hardware names alone: {failed}."
            ),
            Some(format!(
                "{} Otherwise unset SHAMAN_IDENTITY_STORE, or have it name another store.",
                hardware_remediation(failed)
            )),
        )
    }

    /// No new key could be made in the platform credential store, as
    /// `refused` says, and `SHAMAN_IDENTITY_STORE=system` names it alone.
    fn store_alone(refused: &StoreUnavailable) -> Self {
        Self::new(
            IdentityProblemDisposition::RemediationOnly,
            None,
            format!(
                "no new identity key could be made for this server in the platform credential \
                 store, {PLATFORM_STORE}, which SHAMAN_IDENTITY_STORE=system names alone \
                 ({refused:#})."
            ),
            Some(format!(
                "{UNANSWERED_HINT} Otherwise unset SHAMAN_IDENTITY_STORE, or have it name another \
                 store."
            )),
        )
    }

    /// No new key could be made in the `backend`, the login keychain a
    /// Secure Enclave key's blob is kept in being locked, as `cause` says.
    fn unlock_first(backend: &'static str, cause: &HardwareCause) -> Self {
        Self::new(
            IdentityProblemDisposition::FixableUnlock,
            Some(backend),
            format!(
                "no new identity key could be made for this server in the {backend}: {}.",
                cause.told()
            ),
            Some(cause.remediation().to_owned()),
        )
    }

    /// No new key could be made in the `backend`, as `cause` says, and the
    /// machine's identity policy allows no software, `strongest` being the
    /// strongest that would keep it.
    fn fallback_eligible(
        backend: &'static str,
        cause: &HardwareCause,
        strongest: SoftwareFallbackTier,
    ) -> Self {
        Self::new(
            IdentityProblemDisposition::FallbackEligible {
                strongest_software_tier: strongest,
            },
            Some(backend),
            format!(
                "no new identity key could be made for this server in the {backend}: {}.",
                cause.told()
            ),
            Some(format!(
                "{} Otherwise allow this machine alone to keep it in {}, where it is not \
                 hardware-backed, with `shaman server identity allow-software {strongest}`.",
                cause.remediation(),
                software_place(strongest)
            )),
        )
    }

    /// No new key could be made in the `backend`, as `cause` says, nor in
    /// the platform credential store the machine's identity policy allows
    /// instead, as `refused` says; the file is never fallen back to unless
    /// allowed itself.
    fn store_refused_fallback(
        backend: &'static str,
        cause: &HardwareCause,
        refused: &StoreUnavailable,
    ) -> Self {
        Self::new(
            IdentityProblemDisposition::FallbackEligible {
                strongest_software_tier: SoftwareFallbackTier::File,
            },
            Some(backend),
            format!(
                "no new identity key could be made for this server in the {backend} ({}), nor in \
                 {PLATFORM_STORE}, which this machine's identity policy allows instead \
                 ({refused:#}).",
                cause.told()
            ),
            Some(format!(
                "{UNANSWERED_HINT} Otherwise allow this machine alone to keep it in {}, where it \
                 is not hardware-backed, with `shaman server identity allow-software file`.",
                software_place(SoftwareFallbackTier::File)
            )),
        )
    }

    /// What can be done about it.
    #[cfg(test)]
    pub(crate) fn disposition(&self) -> IdentityProblemDisposition {
        self.disposition
    }

    /// The hardware it concerns, where it concerns hardware.
    #[cfg(test)]
    pub(crate) fn hardware_backend(&self) -> Option<&'static str> {
        self.hardware_backend
    }

    /// What failed.
    #[cfg(test)]
    pub(crate) fn cause(&self) -> &str {
        &self.cause
    }

    /// What its user can do about it, where there is anything.
    #[cfg(test)]
    pub(crate) fn remediation(&self) -> Option<&str> {
        self.remediation.as_deref()
    }

    /// It, as the Server's Clients and Peers are told of it: never what a
    /// new identity would end, which is for its own machine alone to say.
    pub(crate) fn problem(&self) -> crate::protocol::IdentityKeyProblem {
        crate::protocol::IdentityKeyProblem {
            disposition: self.disposition.into(),
            hardware_backend: self.hardware_backend.map(str::to_owned),
            cause: self.cause.clone(),
            remediation: self.remediation.clone().unwrap_or_default(),
            blast_radius: None,
        }
    }

    /// The failure of an identity key `error` is, or was caused by, where it
    /// is one.
    pub(crate) fn within(error: &anyhow::Error) -> Option<&Self> {
        error.chain().find_map(|cause| cause.downcast_ref::<Self>())
    }
}

impl From<IdentityProblemDisposition> for crate::protocol::IdentityProblemDisposition {
    fn from(disposition: IdentityProblemDisposition) -> Self {
        match disposition {
            IdentityProblemDisposition::FallbackEligible {
                strongest_software_tier,
            } => Self::FallbackEligible {
                strongest_software_tier: strongest_software_tier.into(),
            },
            IdentityProblemDisposition::FixableUnlock => Self::FixableUnlock,
            IdentityProblemDisposition::ConfirmedPermanentLoss => Self::ConfirmedPermanentLoss,
            IdentityProblemDisposition::RemediationOnly => Self::RemediationOnly,
        }
    }
}

/// `text` with its first letter capitalised, as a sentence begins.
fn capitalised(text: &str) -> String {
    let mut letters = text.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => String::new(),
    }
}

/// Software of the tier `tier`, as its user is told where a key would be
/// kept.
fn software_place(tier: SoftwareFallbackTier) -> String {
    match tier {
        SoftwareFallbackTier::System => format!(
            "the platform credential store, {PLATFORM_STORE}, from which it can be read into \
             memory"
        ),
        SoftwareFallbackTier::File => "an owner-only file in the data directory, which travels \
                                       with its backups and copies"
            .to_owned(),
    }
}

impl std::fmt::Display for IdentityKeyUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.remediation {
            Some(remediation) => write!(formatter, "{} {remediation}", self.cause),
            None => formatter.write_str(&self.cause),
        }
    }
}

impl std::error::Error for IdentityKeyUnavailable {}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::*;
    use crate::{
        secret_store::FakeSecretStore,
        serving::{FakeHardwareKeyStore, FakeKind, hardware::FakeFailure},
    };

    /// The DER SubjectPublicKeyInfo of the PKCS#8 key `private_key`.
    fn public_key_of(private_key: &[u8]) -> Vec<u8> {
        KeyPair::try_from(private_key)
            .unwrap()
            .subject_public_key_info()
    }

    /// Keeping in `store` alone, as `SHAMAN_IDENTITY_STORE=system` keeps a
    /// key: what the platform credential store does with a key is the same
    /// whichever selection put it there, and release builds, which keep a
    /// new key in hardware first, are tried with [`hardware_first`].
    fn kept_in(store: &Arc<FakeSecretStore>) -> IdentityKeeping {
        IdentityKeeping {
            store: store.clone(),
            hardware: Arc::new(crate::serving::NoHardwareKeyStore),
            selection: Selection::chosen(IdentityStoreChoice::System),
            channel: "test".to_owned(),
            store_timeout: Duration::from_secs(10),
        }
    }

    /// What the marker in `directory` says.
    fn marker(directory: &Path) -> serde_json::Value {
        serde_json::from_slice(&fs::read(directory.join("server-identity.json")).unwrap()).unwrap()
    }

    /// The item the marker in `directory` names.
    fn marked_item(directory: &Path) -> ItemId {
        serde_json::from_value(marker(directory)["item"].clone()).unwrap()
    }

    /// The failure of an identity key `error` is, as its user is told it.
    fn told(error: &anyhow::Error) -> String {
        error
            .downcast_ref::<IdentityKeyUnavailable>()
            .unwrap_or_else(|| panic!("worded for the Server's user: {error:#}"))
            .to_string()
    }

    /// What `action` answers, and what it Logs.
    async fn record_log<T>(action: impl Future<Output = T>) -> (T, String) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("identity.log");
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(Arc::new(fs::File::create(&path).unwrap()))
            .finish();
        let answered = {
            let _log = tracing::subscriber::set_default(subscriber);
            action.await
        };
        (answered, fs::read_to_string(path).unwrap())
    }

    /// A disk for a test's key file and marker, which can fail to flush what
    /// it writes having put it in place, as a disk can, and lose what it has
    /// not flushed, as a crash does.
    #[derive(Default)]
    struct FakeDisk {
        /// How many more writes of each file it fails to flush.
        failing: StdMutex<HashMap<PathBuf, usize>>,
        /// What each file it has written but not flushed held when last on
        /// the disk: nothing, where it was not there.
        unflushed: StdMutex<HashMap<PathBuf, Option<Vec<u8>>>>,
    }

    impl FakeDisk {
        /// Fails to flush the next `writes` writes of the file at `path`,
        /// having put each in place.
        fn fail_flushing(&self, path: &Path, writes: usize) {
            self.failing.lock().unwrap().insert(path.to_owned(), writes);
        }

        /// Loses what the disk has not flushed, as a crash does.
        fn crash(&self) {
            for (path, held) in self.unflushed.lock().unwrap().drain() {
                match held {
                    Some(held) => fs::write(&path, held).unwrap(),
                    None => match fs::remove_file(&path) {
                        Err(error) if error.kind() != io::ErrorKind::NotFound => panic!("{error}"),
                        _ => {}
                    },
                }
            }
        }

        /// How an identity key writes its files to this disk.
        fn writing(self: &Arc<Self>) -> WriteFile {
            let disk = Arc::clone(self);
            Arc::new(move |path, contents| disk.write(path, contents))
        }

        /// Writes `contents` as the file at `path`, as the real disk does,
        /// and has it flushed unless it is to fail to.
        fn write(&self, path: &Path, contents: &[u8]) -> Result<()> {
            let held = fs::read(path).ok();
            replace_private_file(path, contents)?;
            let failing = match self.failing.lock().unwrap().get_mut(path) {
                Some(left) if *left > 0 => {
                    *left -= 1;
                    true
                }
                _ => false,
            };
            let mut unflushed = self.unflushed.lock().unwrap();
            if failing {
                unflushed.entry(path.to_owned()).or_insert(held);
                return Err(anyhow!("flush the replacement of {path:?} to the disk"));
            }
            unflushed.remove(path);
            Ok(())
        }
    }

    /// The fake disk loses, at a crash, what it failed to flush, back to
    /// what the disk held before, and nothing it flushed.
    #[test]
    fn the_fake_disk_loses_at_a_crash_what_it_failed_to_flush() {
        let directory = tempfile::tempdir().unwrap();
        let (kept, made, lost) = (
            directory.path().join("kept"),
            directory.path().join("made"),
            directory.path().join("lost"),
        );
        let disk = Arc::new(FakeDisk::default());
        let write = disk.writing();
        write(&kept, b"flushed").unwrap();
        disk.fail_flushing(&kept, 2);
        disk.fail_flushing(&lost, 1);
        write(&kept, b"unflushed").unwrap_err();
        write(&kept, b"unflushed again").unwrap_err();
        write(&made, b"flushed").unwrap();
        write(&lost, b"unflushed").unwrap_err();
        assert_eq!(fs::read(&kept).unwrap(), b"unflushed again");
        assert_eq!(fs::read(&lost).unwrap(), b"unflushed");

        disk.crash();
        assert_eq!(fs::read(&kept).unwrap(), b"flushed");
        assert_eq!(fs::read(&made).unwrap(), b"flushed");
        assert!(!lost.exists());
    }

    #[cfg(unix)]
    fn assert_owner_only(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600,
            "{path:?}"
        );
    }

    /// The key an existing data directory keeps in its identity file is the
    /// Server's identity key, and what the Server signs to prove itself to a
    /// Relay verifies under it.
    #[tokio::test]
    async fn a_data_directorys_key_file_is_its_identity_key_and_signs_as_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("server-identity.pk8");
        let kept = KeyPair::generate().unwrap().serialize_der();
        fs::write(&path, &kept).unwrap();

        let identity = IdentityKey::new(directory.path());
        let public_key = identity.public_key().await.unwrap();
        assert_eq!(public_key, public_key_of(&kept));
        let nonce = [7; shaman_relay_protocol::NONCE_LEN];
        let proof = identity
            .signer()
            .await
            .unwrap()
            .sign(&shaman_relay_protocol::proof_message(
                "wss://relay.example",
                &nonce,
                &public_key,
            ))
            .unwrap();
        assert_eq!(
            shaman_relay_protocol::verify_proof("wss://relay.example", &public_key, &nonce, &proof),
            Ok(())
        );
        assert_eq!(fs::read(&path).unwrap(), kept, "the file is left as it was");
    }

    /// A data directory with the key `key` in its key file, and no marker,
    /// as one kept before markers were.
    fn key_file_with_no_marker(key: &[u8]) -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("server-identity.pk8"), key).unwrap();
        directory
    }

    /// Asserts that `key` has been moved out of the key file in `directory`
    /// into `store`, as it is: the file is gone, the store keeps the key as
    /// the item the marker names, labelled as a new key's item is, and the
    /// marker records the key's fingerprint. The item.
    fn assert_moved_into(store: &FakeSecretStore, directory: &Path, key: &[u8]) -> ItemId {
        assert!(
            !directory.join("server-identity.pk8").exists(),
            "no key is kept in the data directory"
        );
        let item = marked_item(directory);
        assert_eq!(
            marker(directory),
            json!({
                "kept_in": "system_store",
                "item": item.to_string(),
                "fingerprint": fingerprint(&public_key_of(key)),
            })
        );
        #[cfg(unix)]
        assert_owner_only(&directory.join("server-identity.json"));
        assert_eq!(store.contents()[&item], key, "the key is moved as it is");
        assert_eq!(
            store.label(&item).unwrap(),
            format!(
                "Shaman Server identity key (test channel, {})",
                directory.display()
            )
        );
        item
    }

    /// Asserts that `key` is kept in the key file in `directory` still,
    /// as it was, and marked as kept there.
    fn assert_kept_in_file(directory: &Path, key: &[u8]) {
        assert_eq!(
            fs::read(directory.join("server-identity.pk8")).unwrap(),
            key,
            "the file is left as it was"
        );
        assert_eq!(
            marker(directory),
            json!({ "kept_in": "file", "fingerprint": fingerprint(&public_key_of(key)) })
        );
    }

    /// `key` written out as hex, as a Log might carry it.
    fn hex(key: &[u8]) -> String {
        key.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// A key file a data directory kept before it had a marker is moved
    /// into the platform credential store where it answers, as it is: the
    /// same key comes out, the store keeps it as the item the marker names,
    /// and the file is gone. One Log line says the key was moved, where to
    /// and why, and nothing of the key itself; a fresh identity key over
    /// the directory gets the same key from the store.
    #[tokio::test]
    async fn a_key_file_with_no_marker_is_moved_into_the_store() {
        let kept = KeyPair::generate().unwrap().serialize_der();
        let directory = key_file_with_no_marker(&kept);
        let store = Arc::new(FakeSecretStore::default());
        let identity = IdentityKey::kept_in(directory.path(), kept_in(&store));

        let (public_key, log) = record_log(identity.public_key()).await;
        assert_eq!(public_key.unwrap(), public_key_of(&kept));
        let item = assert_moved_into(&store, directory.path(), &kept);
        assert_eq!(store.contents().len(), 1);

        let lines = log.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 1, "{log}");
        assert!(
            lines[0].contains("moved")
                && lines[0].contains("owner-only file")
                && lines[0].contains(PLATFORM_STORE)
                && lines[0].contains(&item.to_string())
                && lines[0].contains("SHAMAN_IDENTITY_STORE=system keeps it there"),
            "{log}"
        );
        assert!(!log.contains(&hex(&kept)), "{log}");

        assert_eq!(
            IdentityKey::kept_in(directory.path(), kept_in(&store))
                .public_key()
                .await
                .unwrap(),
            public_key_of(&kept)
        );
    }

    /// A key the file keeps, marked as kept there — as a debug build keeps
    /// one, and as release builds kept one under ADR-0050 where the platform
    /// credential store did not answer — is moved losslessly by a release
    /// build: it stays in the file while the store does not answer, and is
    /// moved into the store, as it is, at the first load once the store
    /// answers, one Log line saying why.
    #[tokio::test]
    async fn a_key_kept_in_the_file_is_moved_into_the_store_once_it_answers() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(FakeSecretStore::default());
        let release = IdentityKeeping {
            selection: Selection::ReleaseBuild,
            ..kept_in(&store)
        };
        store.set_available(false);
        let public_key = IdentityKey::kept_in(
            directory.path(),
            IdentityKeeping {
                selection: Selection::DebugBuild,
                ..kept_in(&store)
            },
        )
        .public_key()
        .await
        .unwrap();
        let kept = fs::read(directory.path().join("server-identity.pk8")).unwrap();
        assert_kept_in_file(directory.path(), &kept);
        assert_eq!(
            IdentityKey::kept_in(directory.path(), release.clone())
                .public_key()
                .await
                .unwrap(),
            public_key
        );
        assert_kept_in_file(directory.path(), &kept);

        store.set_available(true);
        let (moved, log) =
            record_log(IdentityKey::kept_in(directory.path(), release.clone()).public_key()).await;
        assert_eq!(moved.unwrap(), public_key);
        let item = assert_moved_into(&store, directory.path(), &kept);
        assert!(
            log.lines().any(|line| line.contains("moved")
                && line.contains(&item.to_string())
                && line.contains(
                    "release builds keep a key already kept in software there rather than in a \
                     file"
                )),
            "{log}"
        );
        assert!(!log.contains(&hex(&kept)), "{log}");
        assert_eq!(
            IdentityKey::kept_in(directory.path(), release)
                .public_key()
                .await
                .unwrap(),
            public_key
        );
    }

    /// While the platform credential store does not answer, a key file
    /// keeps the key, whether a marker says so yet or not: it is used, and
    /// nothing is deleted. Each load Logs one line saying the key is kept
    /// in the file, and why it was not moved.
    #[tokio::test]
    async fn a_key_file_is_kept_and_nothing_deleted_while_the_store_does_not_answer() {
        let kept = KeyPair::generate().unwrap().serialize_der();
        let directory = key_file_with_no_marker(&kept);
        let store = Arc::new(FakeSecretStore::default());
        store.set_available(false);

        for _ in 0..2 {
            let identity = IdentityKey::kept_in(directory.path(), kept_in(&store));
            let (public_key, log) = record_log(identity.public_key()).await;
            assert_eq!(public_key.unwrap(), public_key_of(&kept));
            assert_kept_in_file(directory.path(), &kept);
            assert!(store.contents().is_empty());
            let lines = log.lines().collect::<Vec<_>>();
            assert_eq!(lines.len(), 1, "{log}");
            assert!(
                lines[0].contains("owner-only file")
                    && lines[0].contains(PLATFORM_STORE)
                    && lines[0].contains("the secret store is unavailable"),
                "{log}"
            );
        }
    }

    /// A move the platform credential store stops answering partway
    /// through — after it took the key, before it gave it back — leaves the
    /// key in the file, from which that load gets it, and the next load
    /// the store answers finishes the move with the same key.
    #[tokio::test]
    async fn a_move_interrupted_after_the_store_took_the_key_is_finished_at_the_next_load() {
        let kept = KeyPair::generate().unwrap().serialize_der();
        let directory = key_file_with_no_marker(&kept);
        let store = Arc::new(FakeSecretStore::default());

        store.lock_after(1);
        assert_eq!(
            IdentityKey::kept_in(directory.path(), kept_in(&store))
                .public_key()
                .await
                .unwrap(),
            public_key_of(&kept)
        );
        assert_eq!(
            store.contents().into_values().collect::<Vec<_>>(),
            std::slice::from_ref(&kept),
            "the store took the key before it locked"
        );
        assert_kept_in_file(directory.path(), &kept);

        store.set_available(true);
        assert_eq!(
            IdentityKey::kept_in(directory.path(), kept_in(&store))
                .public_key()
                .await
                .unwrap(),
            public_key_of(&kept)
        );
        assert_moved_into(&store, directory.path(), &kept);
    }

    /// A key file left beside a marker naming the item its key was moved
    /// into — as a move stopped before its last step leaves it — is deleted
    /// at the next load that gets the key from the store, and the Log says
    /// so.
    #[tokio::test]
    async fn a_key_file_a_finished_move_left_is_deleted_at_the_next_load() {
        let kept = KeyPair::generate().unwrap().serialize_der();
        let directory = key_file_with_no_marker(&kept);
        let store = Arc::new(FakeSecretStore::default());
        IdentityKey::kept_in(directory.path(), kept_in(&store))
            .public_key()
            .await
            .unwrap();
        let marked = fs::read(directory.path().join("server-identity.json")).unwrap();
        let path = directory.path().join("server-identity.pk8");
        fs::write(&path, &kept).unwrap();

        store.set_available(false);
        IdentityKey::kept_in(directory.path(), kept_in(&store))
            .public_key()
            .await
            .unwrap_err();
        assert_eq!(
            fs::read(&path).unwrap(),
            kept,
            "nothing is deleted while the store does not answer"
        );

        store.set_available(true);
        let identity = IdentityKey::kept_in(directory.path(), kept_in(&store));
        let (public_key, log) = record_log(identity.public_key()).await;
        assert_eq!(public_key.unwrap(), public_key_of(&kept));
        assert!(!path.exists(), "the file left is deleted");
        assert_eq!(
            fs::read(directory.path().join("server-identity.json")).unwrap(),
            marked
        );
        assert_eq!(store.contents().len(), 1);
        assert!(
            log.lines()
                .any(|line| line.contains("owner-only file") && line.contains("is deleted")),
            "{log}"
        );
        assert!(!log.contains(&hex(&kept)), "{log}");
    }

    /// A key file beside a marker naming an item that keeps another key is
    /// no file a move left, and is left as it is.
    #[tokio::test]
    async fn a_key_file_keeping_another_key_than_the_stores_is_left_as_it_is() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(FakeSecretStore::default());
        let public_key = IdentityKey::kept_in(directory.path(), kept_in(&store))
            .public_key()
            .await
            .unwrap();
        let path = directory.path().join("server-identity.pk8");
        let other = KeyPair::generate().unwrap().serialize_der();
        fs::write(&path, &other).unwrap();

        assert_eq!(
            IdentityKey::kept_in(directory.path(), kept_in(&store))
                .public_key()
                .await
                .unwrap(),
            public_key
        );
        assert_eq!(fs::read(&path).unwrap(), other);
    }

    /// A key the platform credential store gives back other than it was
    /// put is not moved: the key file is left as it is and the key is got
    /// from it, the store keeps nothing of it, and the Log says why.
    #[tokio::test]
    async fn a_key_the_store_gives_back_otherwise_is_left_in_its_file() {
        let kept = KeyPair::generate().unwrap().serialize_der();
        let directory = key_file_with_no_marker(&kept);
        let store = Arc::new(FakeSecretStore::default());
        store.mangle();

        for _ in 0..2 {
            let identity = IdentityKey::kept_in(directory.path(), kept_in(&store));
            let (public_key, log) = record_log(identity.public_key()).await;
            assert_eq!(public_key.unwrap(), public_key_of(&kept));
            assert_kept_in_file(directory.path(), &kept);
            assert!(store.contents().is_empty(), "nothing is left in the store");
            assert!(
                log.lines().any(|line| line.contains("owner-only file")
                    && line.contains("gave back another key")),
                "{log}"
            );
        }
    }

    /// A debug build, `SHAMAN_IDENTITY_STORE=file`, and
    /// `SHAMAN_IDENTITY_STORE=hardware`, which names the store a new key is
    /// kept in alone, leave a key file where it is, marked as kept there,
    /// though the platform credential store would take it, and the Log says
    /// why.
    #[tokio::test]
    async fn a_key_file_is_not_moved_where_the_file_is_selected() {
        for (selection, why) in [
            (Selection::DebugBuild, "debug builds keep it there"),
            (
                Selection::chosen(IdentityStoreChoice::File),
                "SHAMAN_IDENTITY_STORE=file keeps it there",
            ),
            (
                Selection::chosen(IdentityStoreChoice::Hardware),
                "SHAMAN_IDENTITY_STORE=hardware names the store a new key is kept in, and moves \
                 no key already kept",
            ),
        ] {
            let kept = KeyPair::generate().unwrap().serialize_der();
            let directory = key_file_with_no_marker(&kept);
            let store = Arc::new(FakeSecretStore::default());
            let keeping = IdentityKeeping {
                selection,
                ..kept_in(&store)
            };

            for _ in 0..2 {
                let identity = IdentityKey::kept_in(directory.path(), keeping.clone());
                let (public_key, log) = record_log(identity.public_key()).await;
                assert_eq!(public_key.unwrap(), public_key_of(&kept));
                assert_kept_in_file(directory.path(), &kept);
                assert!(store.contents().is_empty());
                let lines = log.lines().collect::<Vec<_>>();
                assert_eq!(lines.len(), 1, "{log}");
                assert!(
                    lines[0].contains("owner-only file") && lines[0].contains(why),
                    "{log}"
                );
            }
        }
    }

    /// With no platform credential store to ask, a data directory with no
    /// identity yet has one made at its first use, in its owner-only key
    /// file and marked as kept there, and the same one at every use after.
    #[tokio::test]
    async fn a_first_identity_key_is_made_in_the_owner_only_identity_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("server-identity.pk8");

        let public_key = IdentityKey::new(directory.path())
            .public_key()
            .await
            .unwrap();
        assert_eq!(public_key_of(&fs::read(&path).unwrap()), public_key);
        assert_eq!(marker(directory.path())["kept_in"], "file");
        #[cfg(unix)]
        assert_owner_only(&path);
        assert_eq!(
            IdentityKey::new(directory.path())
                .public_key()
                .await
                .unwrap(),
            public_key
        );
    }

    /// A key file that cannot be read fails each use of the identity key,
    /// saying so, and no key is made over it.
    #[tokio::test]
    async fn an_unreadable_key_file_fails_the_identity_key_and_is_never_made_over() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("server-identity.pk8");
        fs::create_dir(&path).unwrap();

        let error = IdentityKey::new(directory.path())
            .public_key()
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").starts_with("read server identity"),
            "{error:#}"
        );
        assert!(path.is_dir(), "nothing is written in its place");
    }

    /// A first identity key is made into the platform credential store where
    /// it is the store selected and answers: the store keeps it as an item,
    /// and the data directory no key, only an owner-only marker naming the
    /// item beside the key's fingerprint, by which a fresh identity key over
    /// the directory gets the same key. The item is labelled with the
    /// Server's channel and data directory, and one Log line warns where the
    /// key is kept, not hardware-backed, and why, and says nothing of the key
    /// itself.
    #[tokio::test]
    async fn a_first_identity_key_is_made_into_the_store_and_marked_as_kept_there() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(FakeSecretStore::default());
        let identity = IdentityKey::kept_in(directory.path(), kept_in(&store));

        let (public_key, log) = record_log(async {
            let public_key = identity.public_key().await.unwrap();
            identity.signer().await.unwrap().sign(b"message").unwrap();
            public_key
        })
        .await;
        assert!(
            !directory.path().join("server-identity.pk8").exists(),
            "no key is kept in the data directory"
        );
        let item = marked_item(directory.path());
        assert_eq!(
            marker(directory.path()),
            json!({
                "kept_in": "system_store",
                "item": item.to_string(),
                "fingerprint": fingerprint(&public_key),
            })
        );
        #[cfg(unix)]
        assert_owner_only(&directory.path().join("server-identity.json"));
        let kept = store.contents();
        assert_eq!(kept.len(), 1);
        assert_eq!(public_key_of(&kept[&item]), public_key);
        assert_eq!(
            store.label(&item).unwrap(),
            format!(
                "Shaman Server identity key (test channel, {})",
                directory.path().display()
            )
        );

        let lines = log.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 1, "{log}");
        assert!(lines[0].contains(PLATFORM_STORE), "{log}");
        assert!(
            lines[0].contains("WARN")
                && lines[0].contains("not hardware-backed")
                && lines[0].contains("SHAMAN_IDENTITY_STORE=system keeps it there"),
            "{log}"
        );
        assert!(!log.contains(&hex(&kept[&item])), "{log}");

        assert_eq!(
            IdentityKey::kept_in(directory.path(), kept_in(&store))
                .public_key()
                .await
                .unwrap(),
            public_key
        );
    }

    /// A debug build keeps a first identity key in the owner-only file
    /// though the platform credential store would take it, and its Log line
    /// says why.
    #[tokio::test]
    async fn a_debug_build_keeps_a_first_identity_key_in_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(FakeSecretStore::default());
        let identity = IdentityKey::kept_in(
            directory.path(),
            IdentityKeeping {
                selection: Selection::DebugBuild,
                ..kept_in(&store)
            },
        );

        let (public_key, log) = record_log(async { identity.public_key().await.unwrap() }).await;
        assert_eq!(
            public_key_of(&fs::read(directory.path().join("server-identity.pk8")).unwrap()),
            public_key
        );
        assert_eq!(marker(directory.path())["kept_in"], "file");
        assert!(store.contents().is_empty());
        let lines = log.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 1, "{log}");
        assert!(lines[0].contains("debug builds keep it there"), "{log}");
    }

    /// A release build Cargo runs, as every test's Server is, never puts a
    /// key in the platform credential store, though the store would take
    /// it: neither a first key, nor one a key file keeps, with or without a
    /// marker. The store is never asked anything, and the Log says why.
    #[tokio::test]
    async fn a_build_cargo_runs_never_puts_or_moves_a_key_into_the_store() {
        let store = Arc::new(FakeSecretStore::default());
        let keeping = IdentityKeeping {
            selection: Selection::CargoRun,
            ..kept_in(&store)
        };
        let why = "builds Cargo runs keep it there unless SHAMAN_IDENTITY_STORE=system";

        let first = tempfile::tempdir().unwrap();
        let (public_key, log) =
            record_log(IdentityKey::kept_in(first.path(), keeping.clone()).public_key()).await;
        let made = fs::read(first.path().join("server-identity.pk8")).unwrap();
        assert_eq!(public_key.unwrap(), public_key_of(&made));
        assert_kept_in_file(first.path(), &made);
        assert!(log.contains(why), "{log}");

        let kept = KeyPair::generate().unwrap().serialize_der();
        let unmarked = key_file_with_no_marker(&kept);
        // Unmarked, and then marked as kept in the file.
        for _ in 0..2 {
            let identity = IdentityKey::kept_in(unmarked.path(), keeping.clone());
            let (public_key, log) = record_log(identity.public_key()).await;
            assert_eq!(public_key.unwrap(), public_key_of(&kept));
            assert_kept_in_file(unmarked.path(), &kept);
            assert!(log.contains(why), "{log}");
        }

        assert_eq!(store.calls(), 0, "the store is never asked");
        assert!(store.contents().is_empty());
    }

    /// While the platform credential store does not answer, a key its
    /// marker says the store keeps cannot be used, its user is told why,
    /// and nothing is made or written in its place; once the store answers,
    /// the next use gets the key it kept all along.
    #[tokio::test]
    async fn a_key_the_store_keeps_is_never_made_anew_while_the_store_does_not_answer() {
        let directory = tempfile::tempdir().unwrap();
        let marker_path = directory.path().join("server-identity.json");
        let store = Arc::new(FakeSecretStore::default());
        let public_key = IdentityKey::kept_in(directory.path(), kept_in(&store))
            .public_key()
            .await
            .unwrap();
        let marked = fs::read(&marker_path).unwrap();

        store.set_available(false);
        let identity = IdentityKey::kept_in(directory.path(), kept_in(&store));
        let told = told(&identity.public_key().await.unwrap_err());
        assert!(
            told.contains("platform credential store")
                && told.contains(PLATFORM_STORE)
                && told.contains("did not answer")
                && told.contains("no new key was made"),
            "{told}"
        );
        #[cfg(target_os = "macos")]
        assert!(told.contains("security unlock-keychain"), "{told}");
        assert!(identity.signer().await.is_err());
        assert!(
            !directory.path().join("server-identity.pk8").exists(),
            "no key is written to the file"
        );
        assert_eq!(store.contents().len(), 1, "no key is made into the store");
        assert_eq!(fs::read(&marker_path).unwrap(), marked);

        store.set_available(true);
        assert_eq!(identity.public_key().await.unwrap(), public_key);
    }

    /// A key whose item the platform credential store no longer keeps
    /// cannot be used, and nothing is made in its place, at that use or any
    /// after.
    #[tokio::test]
    async fn a_key_the_store_has_lost_is_never_made_anew() {
        let directory = tempfile::tempdir().unwrap();
        let marker_path = directory.path().join("server-identity.json");
        let store = Arc::new(FakeSecretStore::default());
        IdentityKey::kept_in(directory.path(), kept_in(&store))
            .public_key()
            .await
            .unwrap();
        let marked = fs::read(&marker_path).unwrap();
        let item = marked_item(directory.path());
        store.delete(&item).unwrap();

        let identity = IdentityKey::kept_in(directory.path(), kept_in(&store));
        for _ in 0..2 {
            let told = told(&identity.public_key().await.unwrap_err());
            assert!(
                told.contains(&item.to_string())
                    && told.contains(ITEM_GONE)
                    && told.contains("no new key was made"),
                "{told}"
            );
        }
        assert!(store.contents().is_empty());
        assert!(!directory.path().join("server-identity.pk8").exists());
        assert_eq!(fs::read(&marker_path).unwrap(), marked);
    }

    /// A key its store keeps that is not the one its marker records is
    /// never used, and none is made in its place.
    #[tokio::test]
    async fn a_key_other_than_the_one_marked_is_never_used() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(FakeSecretStore::default());
        IdentityKey::kept_in(directory.path(), kept_in(&store))
            .public_key()
            .await
            .unwrap();
        let item = marked_item(directory.path());
        let other = KeyPair::generate().unwrap().serialize_der();
        store.put(&item, "label", &other).unwrap();

        let told = told(
            &IdentityKey::kept_in(directory.path(), kept_in(&store))
                .public_key()
                .await
                .unwrap_err(),
        );
        assert!(
            told.contains(&item.to_string()) && told.contains("is not this server's identity key"),
            "{told}"
        );
        assert_eq!(store.contents()[&item], other);
        assert!(!directory.path().join("server-identity.pk8").exists());
    }

    /// A key file marked as keeping the key that keeps another, or is gone,
    /// is never used, and no key is made in its place.
    #[tokio::test]
    async fn a_key_file_other_than_the_one_marked_or_gone_is_never_used() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("server-identity.pk8");
        IdentityKey::new(directory.path())
            .public_key()
            .await
            .unwrap();
        let other = KeyPair::generate().unwrap().serialize_der();
        fs::write(&path, &other).unwrap();

        let mismatched = told(
            &IdentityKey::new(directory.path())
                .public_key()
                .await
                .unwrap_err(),
        );
        assert!(
            mismatched.contains("an owner-only file")
                && mismatched.contains("is not this server's identity key"),
            "{mismatched}"
        );
        assert_eq!(fs::read(&path).unwrap(), other);

        fs::remove_file(&path).unwrap();
        let gone = told(
            &IdentityKey::new(directory.path())
                .public_key()
                .await
                .unwrap_err(),
        );
        assert!(
            gone.contains("which is gone") && gone.contains("no new key was made"),
            "{gone}"
        );
        assert!(!path.exists());
    }

    /// A marker that cannot be read stands for a key kept somewhere all the
    /// same, so none is made in its place.
    #[tokio::test]
    async fn an_unreadable_marker_fails_the_identity_key_and_is_never_made_over() {
        let directory = tempfile::tempdir().unwrap();
        let marker_path = directory.path().join("server-identity.json");
        fs::write(&marker_path, b"not a marker").unwrap();
        let store = Arc::new(FakeSecretStore::default());

        let error = IdentityKey::kept_in(directory.path(), kept_in(&store))
            .public_key()
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").starts_with("read server identity marker"),
            "{error:#}"
        );
        assert_eq!(fs::read(&marker_path).unwrap(), b"not a marker");
        assert!(!directory.path().join("server-identity.pk8").exists());
        assert!(store.contents().is_empty());
    }

    /// While the platform credential store holds up a call to get the key,
    /// whatever else the Server runs goes on, though it runs on one thread;
    /// the key comes once the store answers.
    #[tokio::test(flavor = "current_thread")]
    async fn a_store_holding_up_the_key_holds_up_nothing_else() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(FakeSecretStore::default());
        let public_key = IdentityKey::kept_in(directory.path(), kept_in(&store))
            .public_key()
            .await
            .unwrap();
        let identity = IdentityKey::kept_in(
            directory.path(),
            IdentityKeeping {
                store_timeout: Duration::from_secs(2),
                ..kept_in(&store)
            },
        );

        let held = store.hold();
        let getting = tokio::spawn({
            let identity = identity.clone();
            async move { identity.public_key().await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!getting.is_finished(), "the store holds the key up still");
        drop(held);
        assert_eq!(getting.await.unwrap().unwrap(), public_key);
    }

    /// A key being made for a use given up on is the key the next use gets:
    /// none is made beside it, nor got again, so the Log says once where
    /// it is kept.
    #[tokio::test(flavor = "current_thread")]
    async fn a_key_made_for_a_use_given_up_on_is_the_key_the_next_use_gets() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(FakeSecretStore::default());
        let identity = IdentityKey::kept_in(directory.path(), kept_in(&store));
        let getting = || {
            let identity = identity.clone();
            tokio::spawn(async move { identity.public_key().await })
        };

        let (public_key, log) = record_log(async {
            let held = store.hold();
            let given_up = getting();
            while store.calls() == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            given_up.abort();
            assert!(given_up.await.unwrap_err().is_cancelled());
            let next = getting();
            tokio::time::sleep(Duration::from_millis(20)).await;
            drop(held);
            next.await.unwrap().unwrap()
        })
        .await;
        assert_eq!(store.contents().len(), 1, "one key is made");
        assert_eq!(
            log.lines()
                .filter(|line| line.contains("Server identity key"))
                .count(),
            1,
            "{log}"
        );
        assert_eq!(
            IdentityKey::kept_in(directory.path(), kept_in(&store))
                .public_key()
                .await
                .unwrap(),
            public_key,
            "the key kept is the key the use got"
        );
    }

    /// A call to get the key that the platform credential store never
    /// answers fails that use, and the next use gets the key all the same:
    /// the store answering again is all it takes, whatever became of that
    /// call.
    #[tokio::test]
    async fn a_key_is_got_at_the_next_use_though_the_store_never_answers_one_call() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(FakeSecretStore::default());
        let public_key = IdentityKey::kept_in(directory.path(), kept_in(&store))
            .public_key()
            .await
            .unwrap();
        let identity = IdentityKey::kept_in(
            directory.path(),
            IdentityKeeping {
                store_timeout: Duration::from_millis(200),
                ..kept_in(&store)
            },
        );

        let stalled = store.stall_next();
        let told = told(&identity.public_key().await.unwrap_err());
        assert!(told.contains("did not answer within 200ms"), "{told}");
        assert_eq!(identity.public_key().await.unwrap(), public_key);
        drop(stalled);
    }

    /// A first key the platform credential store took, whose marker cannot
    /// be written, is not left in the store: that use fails, and the next
    /// one able to write its marker keeps the one key it makes.
    #[tokio::test]
    async fn a_first_key_whose_marker_cannot_be_written_is_not_left_in_the_store() {
        let directory = tempfile::tempdir().unwrap();
        // Nothing can be written in a data directory that is not there.
        let data_dir = directory.path().join("data");
        let store = Arc::new(FakeSecretStore::default());
        let identity = IdentityKey::kept_in(&data_dir, kept_in(&store));

        let error = identity.public_key().await.unwrap_err();
        assert!(
            format!("{error:#}").starts_with("write server identity marker"),
            "{error:#}"
        );
        assert!(store.contents().is_empty(), "the key is taken out again");

        fs::create_dir(&data_dir).unwrap();
        let public_key = identity.public_key().await.unwrap();
        let kept = store.contents();
        assert_eq!(kept.len(), 1);
        assert_eq!(public_key_of(&kept[&marked_item(&data_dir)]), public_key);
    }

    /// After writing the marker naming a new key's item fails, the item is
    /// taken out of the store only where no marker names it: a marker put
    /// in place before the writing failed — its last step, making it
    /// owner-only, failing, say — names it still, and one that cannot be
    /// read may.
    #[test]
    fn a_new_item_is_taken_out_only_where_no_marker_names_it() {
        let item = ItemId::random();
        let written = Marker::SystemStore {
            item,
            fingerprint: "fingerprint".to_owned(),
        };
        let marking = |kept_in| MarkingLeft::after(Ok(Some(kept_in)), &written);
        assert_eq!(
            marking(Marker::SystemStore {
                item,
                fingerprint: "fingerprint".to_owned(),
            }),
            MarkingLeft::Marked
        );
        assert_eq!(
            marking(Marker::SystemStore {
                item: ItemId::random(),
                fingerprint: "fingerprint".to_owned(),
            }),
            MarkingLeft::Unmarked
        );
        assert_eq!(
            marking(Marker::File {
                fingerprint: "fingerprint".to_owned(),
            }),
            MarkingLeft::Unmarked
        );
        assert_eq!(
            marking(Marker::WindowsTpm {
                item,
                fingerprint: "fingerprint".to_owned(),
            }),
            MarkingLeft::Unmarked
        );
        assert_eq!(
            MarkingLeft::after(Ok(None), &written),
            MarkingLeft::Unmarked
        );
        assert_eq!(
            MarkingLeft::after(Err(anyhow!("unreadable")), &written),
            MarkingLeft::Unknown
        );
    }

    /// A first key the platform credential store keeps is never used before
    /// the marker naming its item is on the disk, as a crash could take a
    /// marker that is not, and the next load would make another key in its
    /// place. Where writing the marker fails having put it in place, it is
    /// written again; a use for which it cannot be fails, leaving the item,
    /// and the next use gets the key from it. A crash after any use that got
    /// the key leaves it to the next load.
    #[tokio::test]
    async fn a_first_key_in_the_store_is_never_used_before_its_marker_is_on_the_disk() {
        for unflushed in [1, 2, 3] {
            let directory = tempfile::tempdir().unwrap();
            let marker_path = directory.path().join("server-identity.json");
            let store = Arc::new(FakeSecretStore::default());
            let disk = Arc::new(FakeDisk::default());
            let identity =
                || IdentityKey::written_with(directory.path(), kept_in(&store), disk.writing());

            disk.fail_flushing(&marker_path, unflushed);
            let mut got = None;
            for _ in 0..=unflushed {
                match identity().public_key().await {
                    Ok(public_key) => {
                        got = Some(public_key);
                        break;
                    }
                    Err(error) => {
                        assert!(
                            format!("{error:#}").starts_with("write server identity marker"),
                            "{error:#}"
                        );
                        let kept = store.contents();
                        assert_eq!(kept.len(), 1, "no key is made beside the first");
                        assert!(
                            kept.contains_key(&marked_item(directory.path())),
                            "the item the marker names is left"
                        );
                    }
                }
            }
            let public_key = got.expect("a use gets the key once its marker is on the disk");
            disk.crash();
            assert_eq!(
                identity().public_key().await.unwrap(),
                public_key,
                "a crash takes no key a use got, unflushed {unflushed} times"
            );
            assert_eq!(store.contents().len(), 1);
        }
    }

    /// A first key kept in the file is never used before the file, and the
    /// marker saying the file keeps it, are on the disk, the file first: a
    /// use for which either cannot be flushed fails, and a crash after any
    /// use that got the key leaves it to the next load.
    #[tokio::test]
    async fn a_first_key_in_the_file_is_never_used_before_the_file_is_on_the_disk() {
        for unflushed in ["server-identity.pk8", "server-identity.json"] {
            let directory = tempfile::tempdir().unwrap();
            let store = Arc::new(FakeSecretStore::default());
            let keeping = IdentityKeeping {
                selection: Selection::chosen(IdentityStoreChoice::File),
                ..kept_in(&store)
            };
            let disk = Arc::new(FakeDisk::default());
            let identity =
                || IdentityKey::written_with(directory.path(), keeping.clone(), disk.writing());

            disk.fail_flushing(&directory.path().join(unflushed), 1);
            identity().public_key().await.unwrap_err();
            let public_key = identity().public_key().await.unwrap();
            disk.crash();
            assert_eq!(
                identity().public_key().await.unwrap(),
                public_key,
                "a crash takes no key a use got, {unflushed} unflushed"
            );
        }
    }

    /// Two data directories with one platform credential store between them
    /// have identities of their own, each kept as an item of its own.
    #[tokio::test]
    async fn data_directories_sharing_a_store_have_identities_of_their_own() {
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let store = Arc::new(FakeSecretStore::default());

        let first_key = IdentityKey::kept_in(first.path(), kept_in(&store))
            .public_key()
            .await
            .unwrap();
        let second_key = IdentityKey::kept_in(second.path(), kept_in(&store))
            .public_key()
            .await
            .unwrap();
        assert_ne!(first_key, second_key);
        assert_ne!(marked_item(first.path()), marked_item(second.path()));
        assert_eq!(store.contents().len(), 2);
        assert_eq!(
            IdentityKey::kept_in(first.path(), kept_in(&store))
                .public_key()
                .await
                .unwrap(),
            first_key
        );
    }

    /// A platform credential store that never answers is given up on once
    /// the store timeout has passed, and counts as unavailable: a key it
    /// keeps cannot be used, and a release build with no hardware to keep a
    /// first key offers the file as the strongest software to keep it in,
    /// keeping it nowhere until its machine allows one.
    #[tokio::test]
    async fn a_store_that_never_answers_counts_as_unavailable() {
        let (kept, first) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let store = Arc::new(FakeSecretStore::default());
        let impatient = IdentityKeeping {
            store_timeout: Duration::from_millis(20),
            ..kept_in(&store)
        };
        let kept_key = IdentityKey::kept_in(kept.path(), kept_in(&store))
            .public_key()
            .await
            .unwrap();

        let held = store.hold();
        let told = told(
            &IdentityKey::kept_in(kept.path(), impatient.clone())
                .public_key()
                .await
                .unwrap_err(),
        );
        assert!(told.contains("did not answer within 20ms"), "{told}");
        let error = IdentityKey::kept_in(
            first.path(),
            IdentityKeeping {
                selection: Selection::ReleaseBuild,
                ..impatient
            },
        )
        .public_key()
        .await
        .unwrap_err();
        assert_eq!(
            problem(&error).disposition(),
            IdentityProblemDisposition::FallbackEligible {
                strongest_software_tier: SoftwareFallbackTier::File
            }
        );
        assert!(!first.path().join("server-identity.json").exists());
        drop(held);

        assert_eq!(
            IdentityKey::kept_in(kept.path(), kept_in(&store))
                .public_key()
                .await
                .unwrap(),
            kept_key
        );
    }

    // Hardware first (ADR-0096).

    /// Keeping as a release build keeps a key: in `hardware` first, and in
    /// `store` only as the machine's identity policy allows.
    fn hardware_first(
        store: &Arc<FakeSecretStore>,
        hardware: &Arc<FakeHardwareKeyStore>,
    ) -> IdentityKeeping {
        IdentityKeeping {
            store: store.clone(),
            hardware: hardware.clone(),
            selection: Selection::ReleaseBuild,
            channel: "test".to_owned(),
            store_timeout: Duration::from_secs(10),
        }
    }

    /// Fresh hardware making keys of the kind `kind`, and a fresh platform
    /// credential store.
    fn fresh(kind: FakeKind) -> (Arc<FakeSecretStore>, Arc<FakeHardwareKeyStore>) {
        (
            Arc::new(FakeSecretStore::default()),
            Arc::new(FakeHardwareKeyStore::new(kind)),
        )
    }

    /// Records in `directory` that its machine allows `tier` of software.
    fn allow(directory: &Path, tier: Option<SoftwareFallbackTier>) {
        IdentityPolicy {
            allow_software: tier,
            ..IdentityPolicy::default()
        }
        .write(directory)
        .unwrap();
    }

    /// The failure of an identity key `error` is, as its Server's Clients
    /// read it.
    fn problem(error: &anyhow::Error) -> &IdentityKeyUnavailable {
        error
            .downcast_ref::<IdentityKeyUnavailable>()
            .unwrap_or_else(|| panic!("worded for the Server's user: {error:#}"))
    }

    /// Asserts that `directory` keeps no key, nor any marker of one, and
    /// `store` and `hardware` none.
    fn assert_nothing_made(
        directory: &Path,
        store: &FakeSecretStore,
        hardware: &FakeHardwareKeyStore,
    ) {
        assert!(
            !directory.join("server-identity.json").exists(),
            "no marker"
        );
        assert!(
            !directory.join("server-identity.pk8").exists(),
            "no key file"
        );
        assert!(store.contents().is_empty(), "nothing in the store");
        assert_eq!(hardware.key_count(), 0, "nothing in the hardware");
    }

    /// Where hardware can keep a first key, it does, whatever software the
    /// machine's identity policy allows: the marker records it flat, by the
    /// hardware that keeps it, beside its fingerprint, and holds a Linux
    /// TPM's wrapped blobs itself. Neither the platform credential store nor
    /// the data directory keeps any key; the key signs as itself, and a
    /// fresh identity key over the directory opens the same one.
    #[tokio::test]
    async fn a_first_key_is_made_in_hardware_whatever_software_is_allowed() {
        for kind in [
            FakeKind::MacosSecureEnclave,
            FakeKind::WindowsTpm,
            FakeKind::LinuxTpm,
        ] {
            for allowed in [
                None,
                Some(SoftwareFallbackTier::System),
                Some(SoftwareFallbackTier::File),
            ] {
                let directory = tempfile::tempdir().unwrap();
                allow(directory.path(), allowed);
                let (store, hardware) = fresh(kind);
                let identity =
                    IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware));

                let (public_key, log) = record_log(identity.public_key()).await;
                let public_key = public_key.unwrap();
                let marker = marker(directory.path());
                let mut fields = marker
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>();
                fields.sort_unstable();
                match kind {
                    FakeKind::MacosSecureEnclave => {
                        assert_eq!(marker["kept_in"], "macos_secure_enclave");
                        assert_eq!(fields, ["fingerprint", "item", "kept_in"]);
                    }
                    FakeKind::WindowsTpm => {
                        assert_eq!(marker["kept_in"], "windows_tpm");
                        assert_eq!(fields, ["fingerprint", "item", "kept_in"]);
                    }
                    FakeKind::LinuxTpm => {
                        assert_eq!(marker["kept_in"], "linux_tpm");
                        assert_eq!(
                            fields,
                            [
                                "fingerprint",
                                "kept_in",
                                "parent_srk",
                                "private_blob",
                                "public_blob"
                            ]
                        );
                        assert_eq!(marker["parent_srk"], "transient_owner_ecc_p256");
                        assert_eq!(marker["public_blob"], "ZmFrZSBwdWJsaWM=");
                    }
                }
                assert_eq!(marker["fingerprint"], fingerprint(&public_key));
                #[cfg(unix)]
                assert_owner_only(&directory.path().join("server-identity.json"));
                assert!(!directory.path().join("server-identity.pk8").exists());
                assert_eq!(store.calls(), 0, "the store is never asked");
                assert_eq!(hardware.key_count(), 1);
                assert!(
                    log.contains("made and kept in the") && log.contains("hardware-backed"),
                    "{log}"
                );

                let nonce = [3; shaman_relay_protocol::NONCE_LEN];
                let proof = identity
                    .signer()
                    .await
                    .unwrap()
                    .sign(&shaman_relay_protocol::proof_message(
                        "wss://relay.example",
                        &nonce,
                        &public_key,
                    ))
                    .unwrap();
                assert_eq!(
                    shaman_relay_protocol::verify_proof(
                        "wss://relay.example",
                        &public_key,
                        &nonce,
                        &proof
                    ),
                    Ok(())
                );
                assert_eq!(
                    IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware))
                        .public_key()
                        .await
                        .unwrap(),
                    public_key
                );
                assert_eq!(hardware.key_count(), 1, "no key is made beside it");
            }
        }
    }

    /// Where no hardware can keep a first key, and the machine's identity
    /// policy allows no software, none is made anywhere: the use fails,
    /// telling its user why, what to do about it, and the strongest tier of
    /// software that would keep it — the platform credential store where it
    /// answers, and the file where not. A TPM this user may not use is told
    /// apart from none at all.
    #[tokio::test]
    async fn without_hardware_no_key_is_made_unless_the_machine_allows_software() {
        for (probe, store_answers, strongest) in [
            (
                HardwareProbe::Unavailable(HardwareCause::NoHardware("no TPM".to_owned())),
                true,
                SoftwareFallbackTier::System,
            ),
            (
                HardwareProbe::Unavailable(HardwareCause::NoHardware("no TPM".to_owned())),
                false,
                SoftwareFallbackTier::File,
            ),
            (
                HardwareProbe::FixableBlock(HardwareCause::LinuxTpmPermissionDenied),
                true,
                SoftwareFallbackTier::System,
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let (store, hardware) = fresh(FakeKind::LinuxTpm);
            store.set_available(store_answers);
            hardware.set_probe(probe.clone());
            let identity =
                IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware));

            for _ in 0..2 {
                let error = identity.public_key().await.unwrap_err();
                let problem = problem(&error);
                assert_eq!(
                    problem.disposition(),
                    IdentityProblemDisposition::FallbackEligible {
                        strongest_software_tier: strongest
                    }
                );
                assert_eq!(problem.hardware_backend(), Some("TPM 2.0"));
                assert!(
                    problem
                        .remediation()
                        .unwrap()
                        .contains(&format!("allow-software {strongest}")),
                    "{}",
                    problem.remediation().unwrap()
                );
                if probe == HardwareProbe::FixableBlock(HardwareCause::LinuxTpmPermissionDenied) {
                    assert!(
                        problem
                            .remediation()
                            .unwrap()
                            .starts_with("Run `sudo usermod -aG tss \"$USER\"`"),
                        "{}",
                        problem.remediation().unwrap()
                    );
                    assert!(
                        problem.cause().contains("/dev/tpmrm0"),
                        "{}",
                        problem.cause()
                    );
                }
                assert_nothing_made(directory.path(), &store, &hardware);
            }
        }
    }

    /// Only hardware that is not there at all, or a TPM this user may not
    /// use, lets software keep a first key in its place, as far as the
    /// machine's identity policy allows. Whatever else stands in the way —
    /// a Mac to unlock, a network logon, a prompt Windows would show, a TPM
    /// locked out or busy, hardware failing for a while or for good — is for
    /// its user to put right, and no software keeps the key, whatever the
    /// policy allows; a locked login keychain is to be unlocked. Each stands
    /// alike whether the probe finds it or making the key does, and each is
    /// told without capitalising a domain term.
    #[tokio::test]
    async fn only_missing_hardware_or_a_refusing_tpm_lets_software_keep_a_first_key() {
        use IdentityProblemDisposition::{FallbackEligible, FixableUnlock, RemediationOnly};
        let eligible = FallbackEligible {
            strongest_software_tier: SoftwareFallbackTier::System,
        };
        let cases: [(FakeFailure, IdentityProblemDisposition); 12] = [
            (
                || HardwareError::Unavailable(HardwareCause::NoBackend),
                eligible,
            ),
            (
                || HardwareError::Unavailable(HardwareCause::NoHardware("a VM".to_owned())),
                eligible,
            ),
            (
                || HardwareError::FixableBlock(HardwareCause::LinuxTpmPermissionDenied),
                eligible,
            ),
            (
                || HardwareError::FixableBlock(HardwareCause::MacosKeychainLocked),
                FixableUnlock,
            ),
            (
                || HardwareError::FixableBlock(HardwareCause::MacosKeychainItemMissing),
                RemediationOnly,
            ),
            (
                || HardwareError::FixableBlock(HardwareCause::MacosEnclaveAuthLocked),
                RemediationOnly,
            ),
            (
                || HardwareError::FixableBlock(HardwareCause::WindowsNetworkLogon),
                RemediationOnly,
            ),
            (
                || HardwareError::FixableBlock(HardwareCause::WindowsSilentContext),
                RemediationOnly,
            ),
            (
                || HardwareError::FixableBlock(HardwareCause::TpmLockout),
                RemediationOnly,
            ),
            (
                || HardwareError::FixableBlock(HardwareCause::TpmBusy),
                RemediationOnly,
            ),
            (
                || HardwareError::Transient(anyhow!("TBS reset")),
                RemediationOnly,
            ),
            (
                || HardwareError::PermanentRefusal(PermanentLossReason::WindowsKeyLost),
                RemediationOnly,
            ),
        ];
        for (failure, disposition) in cases {
            let probed = match failure() {
                HardwareError::Unavailable(cause) => Some(HardwareProbe::Unavailable(cause)),
                HardwareError::FixableBlock(cause) => Some(HardwareProbe::FixableBlock(cause)),
                HardwareError::Transient(error) => {
                    Some(HardwareProbe::Transient(error.to_string()))
                }
                // No probe finds a key refused for good: there is none yet.
                HardwareError::PermanentRefusal(_) => None,
            };
            for at_probe in [true, false] {
                if at_probe && probed.is_none() {
                    continue;
                }
                for allowed in [None, Some(SoftwareFallbackTier::System)] {
                    let directory = tempfile::tempdir().unwrap();
                    allow(directory.path(), allowed);
                    let (store, hardware) = fresh(FakeKind::WindowsTpm);
                    match &probed {
                        Some(probe) if at_probe => hardware.set_probe(probe.clone()),
                        _ => hardware.fail_create(Some(failure)),
                    }
                    let made =
                        IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware))
                            .public_key()
                            .await;
                    let case = format!("{:?} at the probe: {at_probe}, {allowed:?}", failure());
                    if allowed.is_some() && disposition == eligible {
                        made.unwrap_or_else(|error| panic!("{case}: {error:#}"));
                        assert_eq!(
                            marker(directory.path())["kept_in"],
                            "system_store",
                            "{case}"
                        );
                        continue;
                    }
                    let error = made
                        .err()
                        .unwrap_or_else(|| panic!("{case}: a key is made"));
                    assert_eq!(problem(&error).disposition(), disposition, "{case}");
                    crate::serving::assert_lowercase_domain_terms(&told(&error));
                    assert_nothing_made(directory.path(), &store, &hardware);
                }
            }
        }
    }

    /// Hardware whose probe does not answer in time is no reason to keep a
    /// first key in software, whatever the machine's identity policy
    /// allows: it may answer the next time, and its user is told to try
    /// again.
    #[tokio::test]
    async fn hardware_whose_probe_does_not_answer_is_to_be_tried_again() {
        let directory = tempfile::tempdir().unwrap();
        allow(directory.path(), Some(SoftwareFallbackTier::File));
        let (store, hardware) = fresh(FakeKind::LinuxTpm);
        let stalled = hardware.stall_next();
        let error = IdentityKey::kept_in(
            directory.path(),
            IdentityKeeping {
                store_timeout: Duration::from_millis(20),
                ..hardware_first(&store, &hardware)
            },
        )
        .public_key()
        .await
        .unwrap_err();
        let problem = problem(&error);
        assert_eq!(
            problem.disposition(),
            IdentityProblemDisposition::RemediationOnly
        );
        assert!(
            problem.cause().contains("did not answer within 20ms"),
            "{}",
            problem.cause()
        );
        assert_eq!(problem.remediation(), Some("Try again shortly."));
        assert_nothing_made(directory.path(), &store, &hardware);
        drop(stalled);
    }

    /// Where no hardware can keep a first key, it is kept in the one tier
    /// of software the machine's identity policy allows, the Log warning
    /// that it is not hardware-backed: in the platform credential store
    /// where the policy allows that, failing where the store cannot take
    /// it rather than falling to the file, and in the file only where the
    /// policy allows the file. A key so kept is got from there from then
    /// on, without asking the hardware, though it later could keep one.
    #[tokio::test]
    async fn software_keeps_a_key_only_as_far_as_the_machine_allows() {
        let unavailable = || {
            HardwareProbe::Unavailable(HardwareCause::NoHardware("a virtual machine".to_owned()))
        };

        // The platform credential store, allowed and answering.
        let directory = tempfile::tempdir().unwrap();
        allow(directory.path(), Some(SoftwareFallbackTier::System));
        let (store, hardware) = fresh(FakeKind::WindowsTpm);
        hardware.set_probe(unavailable());
        let (public_key, log) = record_log(
            IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware)).public_key(),
        )
        .await;
        let public_key = public_key.unwrap();
        assert_eq!(marker(directory.path())["kept_in"], "system_store");
        assert_eq!(store.contents().len(), 1);
        assert!(
            log.contains("WARN") && log.contains("not hardware-backed"),
            "{log}"
        );
        hardware.set_probe(HardwareProbe::Available);
        let touched = hardware.touched();
        assert_eq!(
            IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware))
                .public_key()
                .await
                .unwrap(),
            public_key
        );
        assert_eq!(hardware.touched(), touched, "the hardware is not asked");

        // The platform credential store, allowed but not answering: no key
        // falls to the file.
        let directory = tempfile::tempdir().unwrap();
        allow(directory.path(), Some(SoftwareFallbackTier::System));
        let (store, hardware) = fresh(FakeKind::WindowsTpm);
        hardware.set_probe(unavailable());
        store.set_available(false);
        let error = IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware))
            .public_key()
            .await
            .unwrap_err();
        assert_eq!(
            problem(&error).disposition(),
            IdentityProblemDisposition::FallbackEligible {
                strongest_software_tier: SoftwareFallbackTier::File
            }
        );
        assert_nothing_made(directory.path(), &store, &hardware);

        // The file, allowed.
        let directory = tempfile::tempdir().unwrap();
        allow(directory.path(), Some(SoftwareFallbackTier::File));
        let (store, hardware) = fresh(FakeKind::WindowsTpm);
        hardware.set_probe(unavailable());
        let (public_key, log) = record_log(
            IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware)).public_key(),
        )
        .await;
        let kept = fs::read(directory.path().join("server-identity.pk8")).unwrap();
        assert_eq!(public_key.unwrap(), public_key_of(&kept));
        assert_kept_in_file(directory.path(), &kept);
        assert!(
            store.contents().is_empty(),
            "the file is not moved into the store"
        );
        assert!(
            log.contains("WARN") && log.contains("not hardware-backed"),
            "{log}"
        );
    }

    /// Where the Secure Enclave is there but the login keychain its key's
    /// blob would be kept in is locked, unlocking it is what its user is
    /// told to do: no software is fallen back to, whatever the machine
    /// allows short of the file, which alone a headless Mac's user can
    /// allow.
    #[tokio::test]
    async fn a_locked_login_keychain_is_to_be_unlocked_not_fallen_back_from() {
        for allowed in [None, Some(SoftwareFallbackTier::System)] {
            let directory = tempfile::tempdir().unwrap();
            allow(directory.path(), allowed);
            let (store, hardware) = fresh(FakeKind::MacosSecureEnclave);
            hardware.set_probe(HardwareProbe::FixableBlock(
                HardwareCause::MacosKeychainLocked,
            ));
            let error = IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware))
                .public_key()
                .await
                .unwrap_err();
            let problem = problem(&error);
            assert_eq!(
                problem.disposition(),
                IdentityProblemDisposition::FixableUnlock
            );
            assert_eq!(problem.hardware_backend(), Some("Secure Enclave"));
            assert!(
                problem
                    .remediation()
                    .unwrap()
                    .contains("security unlock-keychain"),
                "{}",
                problem.remediation().unwrap()
            );
            assert_nothing_made(directory.path(), &store, &hardware);
        }

        let directory = tempfile::tempdir().unwrap();
        allow(directory.path(), Some(SoftwareFallbackTier::File));
        let (store, hardware) = fresh(FakeKind::MacosSecureEnclave);
        hardware.set_probe(HardwareProbe::FixableBlock(
            HardwareCause::MacosKeychainLocked,
        ));
        IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware))
            .public_key()
            .await
            .unwrap();
        assert_eq!(marker(directory.path())["kept_in"], "file");
    }

    /// `SHAMAN_IDENTITY_STORE` names the one store a first key is kept in,
    /// whatever the machine's identity policy allows: hardware that cannot
    /// keep it, or a platform credential store that cannot, fails the use,
    /// saying so, and no key is kept anywhere else. A file it names keeps
    /// the key without asking the hardware, the Log warning that it is not
    /// hardware-backed.
    #[tokio::test]
    async fn shaman_identity_store_names_the_one_store_a_first_key_is_kept_in() {
        let chosen = |store: &Arc<FakeSecretStore>,
                      hardware: &Arc<FakeHardwareKeyStore>,
                      choice| IdentityKeeping {
            selection: Selection::chosen(choice),
            ..hardware_first(store, hardware)
        };

        let directory = tempfile::tempdir().unwrap();
        allow(directory.path(), Some(SoftwareFallbackTier::File));
        let (store, hardware) = fresh(FakeKind::LinuxTpm);
        hardware.set_probe(HardwareProbe::Unavailable(HardwareCause::NoHardware(
            "ENOENT".to_owned(),
        )));
        let identity = IdentityKey::kept_in(
            directory.path(),
            chosen(&store, &hardware, IdentityStoreChoice::Hardware),
        );
        let error = identity.public_key().await.unwrap_err();
        let said = told(&error);
        assert_eq!(
            problem(&error).disposition(),
            IdentityProblemDisposition::RemediationOnly
        );
        assert!(said.contains("SHAMAN_IDENTITY_STORE=hardware"), "{said}");
        assert_nothing_made(directory.path(), &store, &hardware);
        hardware.set_probe(HardwareProbe::Available);
        identity.public_key().await.unwrap();
        assert_eq!(marker(directory.path())["kept_in"], "linux_tpm");

        let directory = tempfile::tempdir().unwrap();
        let (store, hardware) = fresh(FakeKind::LinuxTpm);
        store.set_available(false);
        let error = IdentityKey::kept_in(
            directory.path(),
            chosen(&store, &hardware, IdentityStoreChoice::System),
        )
        .public_key()
        .await
        .unwrap_err();
        let said = told(&error);
        assert!(
            said.contains("SHAMAN_IDENTITY_STORE=system") && said.contains(PLATFORM_STORE),
            "{said}"
        );
        assert_nothing_made(directory.path(), &store, &hardware);
        assert_eq!(hardware.touched(), 0);

        let directory = tempfile::tempdir().unwrap();
        let (store, hardware) = fresh(FakeKind::LinuxTpm);
        let (public_key, log) = record_log(
            IdentityKey::kept_in(
                directory.path(),
                chosen(&store, &hardware, IdentityStoreChoice::File),
            )
            .public_key(),
        )
        .await;
        public_key.unwrap();
        assert_eq!(marker(directory.path())["kept_in"], "file");
        assert!(
            log.contains("WARN") && log.contains("SHAMAN_IDENTITY_STORE=file keeps it there"),
            "{log}"
        );
        assert_eq!(hardware.touched(), 0);
        assert_eq!(store.calls(), 0);
    }

    /// A debug build and a build Cargo runs never ask the hardware anything,
    /// though it could keep a key: each keeps its keys in the file, its Log
    /// saying so and warning of nothing, so no developer's build or test
    /// touches the hardware of the machine it runs on.
    #[tokio::test]
    async fn builds_keeping_keys_in_software_never_touch_the_hardware() {
        for selection in [Selection::DebugBuild, Selection::CargoRun] {
            let directory = tempfile::tempdir().unwrap();
            let (store, hardware) = fresh(FakeKind::MacosSecureEnclave);
            let keeping = IdentityKeeping {
                selection,
                ..hardware_first(&store, &hardware)
            };
            let (got, log) = record_log(async {
                IdentityKey::kept_in(directory.path(), keeping.clone())
                    .public_key()
                    .await?;
                IdentityKey::kept_in(directory.path(), keeping)
                    .public_key()
                    .await
            })
            .await;
            got.unwrap();
            assert_eq!(marker(directory.path())["kept_in"], "file");
            assert!(
                log.contains("INFO") && !log.contains("WARN"),
                "{selection:?} keeps its key quietly: {log}"
            );
            assert_eq!(hardware.touched(), 0, "{selection:?}");
        }
    }

    /// Existing keys kept in software load as they are where hardware comes
    /// first, the hardware never asked: one the platform credential store
    /// keeps, and a key file, with or without a marker, which is moved into
    /// the store unless the machine's identity policy allows the file.
    #[tokio::test]
    async fn keys_kept_in_software_load_as_they_are_where_hardware_comes_first() {
        let (store, hardware) = fresh(FakeKind::WindowsTpm);

        let kept = KeyPair::generate().unwrap().serialize_der();
        let unmarked = key_file_with_no_marker(&kept);
        let public_key = IdentityKey::kept_in(unmarked.path(), hardware_first(&store, &hardware))
            .public_key()
            .await
            .unwrap();
        assert_eq!(public_key, public_key_of(&kept));
        assert_moved_into(&store, unmarked.path(), &kept);
        assert_eq!(
            IdentityKey::kept_in(unmarked.path(), hardware_first(&store, &hardware))
                .public_key()
                .await
                .unwrap(),
            public_key
        );

        let kept = KeyPair::generate().unwrap().serialize_der();
        let allowing_file = key_file_with_no_marker(&kept);
        allow(allowing_file.path(), Some(SoftwareFallbackTier::File));
        for _ in 0..2 {
            let identity =
                IdentityKey::kept_in(allowing_file.path(), hardware_first(&store, &hardware));
            let (public_key, log) = record_log(identity.public_key()).await;
            assert_eq!(public_key.unwrap(), public_key_of(&kept));
            assert_kept_in_file(allowing_file.path(), &kept);
            assert!(log.contains("identity policy allows the file"), "{log}");
        }

        assert_eq!(hardware.touched(), 0, "the hardware is never asked");
    }

    /// A build as it ships warns, once each time it gets it, that a key it
    /// gets from software — the platform credential store, or a key file
    /// with a marker or without — is not hardware-backed, saying how to move
    /// it, without asking the hardware, whether hardware comes first or
    /// `SHAMAN_IDENTITY_STORE` names the store; a debug build and a build
    /// Cargo runs get the same keys warning of nothing.
    #[tokio::test]
    async fn only_a_build_as_it_ships_warns_of_a_key_it_gets_from_software() {
        use IdentityStoreChoice::{File, System};
        let warned = |log: &str| {
            log.lines()
                .filter(|line| {
                    line.contains("WARN")
                        && line.contains("not hardware-backed")
                        && line.contains("shaman server identity rotate --yes")
                })
                .count()
        };
        let selections = [
            (Selection::ReleaseBuild, true),
            (Selection::for_build(false, false, Some(System)), true),
            (Selection::for_build(false, false, Some(File)), true),
            (Selection::DebugBuild, false),
            (Selection::CargoRun, false),
            (Selection::for_build(true, false, Some(System)), false),
            (Selection::for_build(false, true, Some(File)), false),
        ];

        for (selection, warns) in selections {
            for kept_in in ["system_store", "file", "unmarked"] {
                let (store, hardware) = fresh(FakeKind::LinuxTpm);
                let directory = match kept_in {
                    "unmarked" => {
                        key_file_with_no_marker(&KeyPair::generate().unwrap().serialize_der())
                    }
                    _ => {
                        let directory = tempfile::tempdir().unwrap();
                        let made_by = match kept_in {
                            "system_store" => Selection::chosen(System),
                            _ => Selection::DebugBuild,
                        };
                        IdentityKey::kept_in(
                            directory.path(),
                            IdentityKeeping {
                                selection: made_by,
                                ..hardware_first(&store, &hardware)
                            },
                        )
                        .public_key()
                        .await
                        .unwrap();
                        assert_eq!(marker(directory.path())["kept_in"], kept_in);
                        directory
                    }
                };
                let identity = IdentityKey::kept_in(
                    directory.path(),
                    IdentityKeeping {
                        selection,
                        ..hardware_first(&store, &hardware)
                    },
                );
                let (got, log) = record_log(async {
                    identity.public_key().await.unwrap();
                    identity.public_key().await
                })
                .await;
                got.unwrap();
                let case = format!("{selection:?}, kept in {kept_in}");
                assert_eq!(warned(&log), usize::from(warns), "{case}: {log}");
                if !warns {
                    assert!(!log.contains("WARN"), "{case}: {log}");
                }
                assert_eq!(hardware.touched(), 0, "{case}: the hardware is never asked");
            }
        }
    }

    /// A first key made in hardware is never used before the marker naming
    /// it is on the disk: where writing the marker fails having put it in
    /// place, it is written again, and a use for which it cannot be fails,
    /// leaving the key the marker names; the next use gets it. A crash
    /// after any use that got the key leaves it to the next load, and no
    /// key is made beside it.
    #[tokio::test]
    async fn a_first_key_in_hardware_is_never_used_before_its_marker_is_on_the_disk() {
        for kind in [FakeKind::MacosSecureEnclave, FakeKind::LinuxTpm] {
            for unflushed in [1, 2, 3] {
                let directory = tempfile::tempdir().unwrap();
                let marker_path = directory.path().join("server-identity.json");
                let (store, hardware) = fresh(kind);
                let disk = Arc::new(FakeDisk::default());
                let identity = || {
                    IdentityKey::written_with(
                        directory.path(),
                        hardware_first(&store, &hardware),
                        disk.writing(),
                    )
                };

                disk.fail_flushing(&marker_path, unflushed);
                let mut got = None;
                for _ in 0..=unflushed {
                    match identity().public_key().await {
                        Ok(public_key) => {
                            got = Some(public_key);
                            break;
                        }
                        Err(error) => {
                            assert!(
                                format!("{error:#}").starts_with("write server identity marker"),
                                "{error:#}"
                            );
                            assert_eq!(hardware.key_count(), 1, "no key is made beside the first");
                        }
                    }
                }
                let public_key = got.expect("a use gets the key once its marker is on the disk");
                disk.crash();
                assert_eq!(
                    identity().public_key().await.unwrap(),
                    public_key,
                    "a crash takes no key a use got, {kind:?} unflushed {unflushed} times"
                );
                assert_eq!(hardware.key_count(), 1);
            }
        }
    }

    /// A first key made in hardware whose marker cannot be written, or that
    /// refuses its first signature, is deleted from the hardware, as no
    /// marker names it: that use fails, and the next able to keep its
    /// marker keeps the one key it makes.
    #[tokio::test]
    async fn a_first_key_in_hardware_that_cannot_be_used_is_deleted() {
        let directory = tempfile::tempdir().unwrap();
        // Nothing can be written in a data directory that is not there.
        let data_dir = directory.path().join("data");
        let (store, hardware) = fresh(FakeKind::WindowsTpm);
        let identity = IdentityKey::kept_in(&data_dir, hardware_first(&store, &hardware));
        let error = identity.public_key().await.unwrap_err();
        assert!(
            format!("{error:#}").starts_with("write server identity marker"),
            "{error:#}"
        );
        assert_eq!(hardware.key_count(), 0, "the key is deleted");
        assert_eq!(
            hardware.deleted_while_open(),
            0,
            "the key is deleted once its handle is closed"
        );

        hardware.refuse_signing_after(Some(0));
        fs::create_dir(&data_dir).unwrap();
        let error = identity.public_key().await.unwrap_err();
        let problem = problem(&error);
        assert_eq!(
            problem.disposition(),
            IdentityProblemDisposition::RemediationOnly
        );
        assert!(
            problem
                .cause()
                .contains("no new identity key could be made for this server"),
            "{}",
            problem.cause()
        );
        assert_nothing_made(&data_dir, &store, &hardware);
        assert_eq!(hardware.deleted_while_open(), 0);

        hardware.refuse_signing_after(None);
        identity.public_key().await.unwrap();
        assert_eq!(hardware.key_count(), 1);
        assert_eq!(marker(&data_dir)["kept_in"], "windows_tpm");
    }

    /// A key the marker says hardware keeps is never used before the marker
    /// is written again, for good: a use for which it cannot be fails, and
    /// the next gets the key.
    #[tokio::test]
    async fn a_hardware_marker_is_on_the_disk_before_its_key_is_used() {
        for kind in [FakeKind::MacosSecureEnclave, FakeKind::LinuxTpm] {
            let directory = tempfile::tempdir().unwrap();
            let marker_path = directory.path().join("server-identity.json");
            let (store, hardware) = fresh(kind);
            let disk = Arc::new(FakeDisk::default());
            let identity = || {
                IdentityKey::written_with(
                    directory.path(),
                    hardware_first(&store, &hardware),
                    disk.writing(),
                )
            };
            let public_key = identity().public_key().await.unwrap();
            let marked = fs::read(&marker_path).unwrap();

            disk.fail_flushing(&marker_path, 1);
            let error = identity().public_key().await.unwrap_err();
            assert!(
                format!("{error:#}").starts_with("write server identity marker"),
                "{error:#}"
            );
            assert_eq!(identity().public_key().await.unwrap(), public_key);
            assert_eq!(fs::read(&marker_path).unwrap(), marked);
            assert_eq!(hardware.key_count(), 1);
        }
    }

    /// Hardware refusing a key at its first signature, as a Secure Enclave
    /// refuses a blob of another Mac's, is caught before the key is held:
    /// the use fails as a key lost for good, nothing is made in its place,
    /// and once the hardware signs with it, the next use gets it.
    #[tokio::test]
    async fn a_key_refused_at_its_first_signature_is_never_held() {
        let directory = tempfile::tempdir().unwrap();
        let (store, hardware) = fresh(FakeKind::MacosSecureEnclave);
        let public_key = IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware))
            .public_key()
            .await
            .unwrap();
        let marked = marker(directory.path());

        hardware.refuse_signing_after(Some(0));
        let identity = IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware));
        let error = identity.public_key().await.unwrap_err();
        let problem = problem(&error);
        assert_eq!(
            problem.disposition(),
            IdentityProblemDisposition::ConfirmedPermanentLoss
        );
        assert_eq!(problem.hardware_backend(), Some("Secure Enclave"));
        assert!(
            problem
                .remediation()
                .unwrap()
                .starts_with("Start again with a new identity"),
            "{}",
            problem.remediation().unwrap()
        );
        assert_eq!(marker(directory.path()), marked);
        assert_eq!(hardware.key_count(), 1, "no key is made in its place");
        assert!(!directory.path().join("server-identity.pk8").exists());

        hardware.refuse_signing_after(None);
        assert_eq!(identity.public_key().await.unwrap(), public_key);
    }

    /// A key the hardware has lost, or refuses, for good is told apart from
    /// one it may give up yet: a cleared TPM's, one wrapped by another TPM,
    /// one in another platform's hardware, or one that is not the key the
    /// marker records is lost for good; an item the login keychain no
    /// longer keeps, as a password reset leaves it, a locked keychain, and
    /// hardware failing for a while are not. Whichever, nothing is made in
    /// its place, and the marker is left as it was.
    #[tokio::test]
    async fn keys_lost_for_good_are_told_apart_from_keys_that_may_be_got_yet() {
        use IdentityProblemDisposition::{ConfirmedPermanentLoss, FixableUnlock, RemediationOnly};

        /// A data directory whose key `hardware` keeps, made as `kind`.
        async fn made(kind: FakeKind) -> (tempfile::TempDir, Arc<FakeHardwareKeyStore>) {
            let directory = tempfile::tempdir().unwrap();
            let (store, hardware) = fresh(kind);
            IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware))
                .public_key()
                .await
                .unwrap();
            (directory, hardware)
        }

        /// What a use of the key in `directory` is told, kept by `hardware`.
        async fn refused(
            directory: &Path,
            hardware: Arc<dyn HardwareKeyStore>,
        ) -> (IdentityProblemDisposition, String) {
            let marked = fs::read(directory.join("server-identity.json")).unwrap();
            let store = Arc::new(FakeSecretStore::default());
            let error = IdentityKey::kept_in(
                directory,
                IdentityKeeping {
                    hardware,
                    ..hardware_first(
                        &store,
                        &Arc::new(FakeHardwareKeyStore::new(FakeKind::LinuxTpm)),
                    )
                },
            )
            .public_key()
            .await
            .unwrap_err();
            assert_eq!(
                fs::read(directory.join("server-identity.json")).unwrap(),
                marked
            );
            assert!(!directory.join("server-identity.pk8").exists());
            assert!(store.contents().is_empty());
            (problem(&error).disposition(), told(&error))
        }

        for (kind, disposition, says) in [
            (
                FakeKind::LinuxTpm,
                ConfirmedPermanentLoss,
                "refuses the key",
            ),
            (
                FakeKind::WindowsTpm,
                ConfirmedPermanentLoss,
                "no longer keeps the key",
            ),
            (
                FakeKind::MacosSecureEnclave,
                RemediationOnly,
                "login_renamed_1",
            ),
        ] {
            let (directory, hardware) = made(kind).await;
            hardware.clear();
            let (refused, told) = refused(directory.path(), hardware.clone()).await;
            assert_eq!(refused, disposition, "{kind:?}: {told}");
            assert!(told.contains(says), "{told}");
            assert_eq!(hardware.key_count(), 0, "nothing is made in its place");
        }

        let (directory, hardware) = made(FakeKind::MacosSecureEnclave).await;
        hardware.fail_open(Some(|| {
            HardwareError::FixableBlock(HardwareCause::MacosKeychainLocked)
        }));
        let (disposition, told) = refused(directory.path(), hardware.clone()).await;
        assert_eq!(disposition, FixableUnlock, "{told}");
        hardware.fail_open(Some(|| HardwareError::Transient(anyhow!("TBS reset"))));
        let (disposition, told) = refused(directory.path(), hardware.clone()).await;
        assert_eq!(disposition, RemediationOnly, "{told}");
        assert!(told.contains("TBS reset"), "{told}");

        // A key the marker records by another fingerprint than the key's.
        hardware.fail_open(None);
        let path = directory.path().join("server-identity.json");
        let mut marked = marker(directory.path());
        marked["fingerprint"] = json!("sha256:another");
        fs::write(&path, serde_json::to_vec(&marked).unwrap()).unwrap();
        let (disposition, told) = refused(directory.path(), hardware.clone()).await;
        assert_eq!(disposition, ConfirmedPermanentLoss, "{told}");
        assert!(told.contains("is not this server's"), "{told}");

        // A marker copied from a machine of another platform.
        let foreign = if cfg!(target_os = "macos") {
            json!({ "kept_in": "windows_tpm", "item": ItemId::random().to_string(), "fingerprint": "sha256:x" })
        } else {
            json!({ "kept_in": "macos_secure_enclave", "item": ItemId::random().to_string(), "fingerprint": "sha256:x" })
        };
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("server-identity.json"),
            serde_json::to_vec(&foreign).unwrap(),
        )
        .unwrap();
        let (disposition, told) = refused(
            directory.path(),
            Arc::new(crate::serving::NoHardwareKeyStore),
        )
        .await;
        assert_eq!(disposition, ConfirmedPermanentLoss, "{told}");
        assert!(told.contains("another platform"), "{told}");
    }

    /// A marker of a newer Shaman's, with a field this one does not know, is
    /// never taken for no marker: no key is made over it.
    #[tokio::test]
    async fn a_hardware_marker_with_fields_unknown_fails_and_is_never_made_over() {
        let directory = tempfile::tempdir().unwrap();
        let (store, hardware) = fresh(FakeKind::WindowsTpm);
        let marker_path = directory.path().join("server-identity.json");
        let written = serde_json::to_vec(&json!({
            "kept_in": "windows_tpm",
            "item": ItemId::random().to_string(),
            "fingerprint": "sha256:x",
            "attested": true,
        }))
        .unwrap();
        fs::write(&marker_path, &written).unwrap();
        let error = IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware))
            .public_key()
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").starts_with("read server identity marker"),
            "{error:#}"
        );
        assert_eq!(fs::read(&marker_path).unwrap(), written);
        assert_eq!(hardware.touched(), 0);
    }

    /// Hardware refusing a key for good while it is in use, as a TPM
    /// cleared under a running Server does, ends what is held of it: the
    /// Log says why, and the next use gets it afresh, finding out whether
    /// the hardware still refuses it. A refusal of a signer from before
    /// then ends nothing held since.
    #[tokio::test]
    async fn hardware_refusing_a_key_in_use_lets_go_of_it() {
        let directory = tempfile::tempdir().unwrap();
        let (store, hardware) = fresh(FakeKind::LinuxTpm);
        // The key signs its certificate, and once more.
        hardware.refuse_signing_after(Some(2));
        let identity = IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware));
        let public_key = identity.public_key().await.unwrap();
        let signer = identity.signer().await.unwrap();
        signer.sign(b"once more").unwrap();
        assert_eq!(identity.generation(), 0);

        let (refused, log) = record_log(async { signer.sign(b"refused") }).await;
        let error = refused.unwrap_err();
        assert!(
            matches!(
                hardware_error(&error),
                Some(HardwareError::PermanentRefusal(_))
            ),
            "{error:#}"
        );
        assert_eq!(identity.generation(), 1, "what was held is let go of");
        assert!(
            log.contains("ERROR")
                && log.contains("can no longer be used")
                && log.contains("/serve"),
            "{log}"
        );
        assert_eq!(
            identity.fingerprint().unwrap(),
            Some(fingerprint(&public_key)),
            "its fingerprint is known still"
        );

        hardware.refuse_signing_after(Some(0));
        let error = identity.public_key().await.unwrap_err();
        assert_eq!(
            problem(&error).disposition(),
            IdentityProblemDisposition::ConfirmedPermanentLoss
        );

        hardware.refuse_signing_after(None);
        assert_eq!(identity.public_key().await.unwrap(), public_key);
        signer.sign(b"refused again").unwrap_err();
        assert_eq!(
            identity.generation(),
            1,
            "a signer from before ends nothing"
        );
        identity.signer().await.unwrap().sign(b"signs").unwrap();
    }

    /// A key can be replaced while the Server runs, or let go of: each
    /// starts a new generation, a replacement is what every use gets from
    /// then on, and a key let go of is got afresh by the next use.
    #[tokio::test]
    async fn a_key_is_replaced_or_let_go_of_while_the_server_runs() {
        let directory = tempfile::tempdir().unwrap();
        let identity = IdentityKey::new(directory.path());
        let kept = identity.public_key().await.unwrap();
        assert_eq!(identity.generation(), 0);

        let replacement = KeyPair::generate().unwrap();
        let signer =
            IdentitySigner::new(SoftwareSigner::from_pkcs8(&replacement.serialize_der()).unwrap())
                .unwrap();
        assert_eq!(identity.swap(signer).unwrap(), 1);
        let replaced = identity.public_key().await.unwrap();
        assert_eq!(replaced, replacement.subject_public_key_info());
        assert_eq!(
            identity.fingerprint().unwrap(),
            Some(fingerprint(&replaced))
        );
        assert!(identity.inspect().unwrap().held);

        assert_eq!(identity.clear(), 2);
        assert!(!identity.inspect().unwrap().held);
        assert_eq!(
            identity.public_key().await.unwrap(),
            kept,
            "got afresh from its file"
        );
        assert_eq!(identity.generation(), 2);
    }

    /// A replacement kept in the key file that keeps the key it replaces is
    /// never left half in place: where the file or its marker cannot be
    /// written for good, the key replaced stands, across a crash too, and
    /// loads as itself; once both are, the replacement does.
    #[tokio::test]
    async fn a_replacement_in_the_key_file_never_strands_the_key_it_replaces() {
        let directory = tempfile::tempdir().unwrap();
        let disk = Arc::new(FakeDisk::default());
        let keeping = IdentityKeeping {
            selection: Selection::chosen(IdentityStoreChoice::File),
            ..IdentityKeeping::in_file()
        };
        let identity = IdentityKey::written_with(directory.path(), keeping.clone(), disk.writing());
        let old = identity.public_key().await.unwrap();
        let loads = || async {
            IdentityKey::kept_in(directory.path(), keeping.clone())
                .public_key()
                .await
                .unwrap()
        };

        for failing in ["server-identity.json", "server-identity.pk8"] {
            let replacement = identity.make_replacement().await.unwrap();
            disk.fail_flushing(&directory.path().join(failing), 1);
            identity.take_up(replacement).await.unwrap_err();
            disk.crash();
            assert_eq!(
                loads().await,
                old,
                "{failing} failing leaves the key replaced"
            );
            assert_eq!(identity.public_key().await.unwrap(), old);
        }

        let replacement = identity.make_replacement().await.unwrap();
        identity.take_up(replacement).await.unwrap();
        disk.crash();
        let new = identity.public_key().await.unwrap();
        assert_ne!(new, old);
        assert_eq!(loads().await, new);
    }

    /// Letting go of a key kept in the file deletes the file before its
    /// marker: where the marker cannot then be deleted, no key file is left
    /// for the next load to take up as the key.
    #[tokio::test]
    async fn letting_go_never_leaves_an_unmarked_key_file_to_be_taken_up() {
        let directory = tempfile::tempdir().unwrap();
        let identity = IdentityKey::new(directory.path());
        let old = identity.public_key().await.unwrap();
        // Nothing can delete a directory holding something as a file.
        let marker = directory.path().join("server-identity.json");
        fs::remove_file(&marker).unwrap();
        fs::create_dir(&marker).unwrap();
        fs::write(marker.join("held"), b"").unwrap();

        identity.let_go().await.unwrap_err();
        assert!(!directory.path().join("server-identity.pk8").exists());
        fs::remove_dir_all(&marker).unwrap();
        assert_ne!(
            IdentityKey::new(directory.path())
                .public_key()
                .await
                .unwrap(),
            old,
            "the key let go of is never taken up again"
        );
    }

    /// A key replaced while the hardware goes on to refuse the one let go
    /// of: the refusal ends nothing, finding its generation over, and no
    /// generation is had twice.
    #[tokio::test]
    async fn a_refusal_of_a_key_replaced_ends_nothing_held_since() {
        let directory = tempfile::tempdir().unwrap();
        let (store, hardware) = fresh(FakeKind::LinuxTpm);
        // The key signs its certificate, and refuses from then on.
        hardware.refuse_signing_after(Some(1));
        let identity = IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware));
        identity.public_key().await.unwrap();
        let let_go = identity.signer().await.unwrap();

        let replacement = KeyPair::generate().unwrap();
        let signer =
            IdentitySigner::new(SoftwareSigner::from_pkcs8(&replacement.serialize_der()).unwrap())
                .unwrap();
        assert_eq!(identity.swap(signer).unwrap(), 1);
        let_go.sign(b"refused").unwrap_err();
        assert_eq!(identity.generation(), 1);
        assert!(
            identity.inspect().unwrap().held,
            "the replacement is held still"
        );
        assert_eq!(
            identity.public_key().await.unwrap(),
            replacement.subject_public_key_info()
        );
        assert_eq!(identity.clear(), 2);
    }

    /// How a key stands is read from the data directory alone, asking
    /// neither the platform credential store nor the hardware anything:
    /// nothing, before a key is made; where the marker, or a key file with
    /// none, says it is kept; and what the machine's identity policy says.
    /// Nor is the hardware asked anything until the key is first used.
    #[tokio::test]
    async fn how_a_key_stands_is_read_without_asking_any_store() {
        let directory = tempfile::tempdir().unwrap();
        let (store, hardware) = fresh(FakeKind::WindowsTpm);
        let identity = IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware));
        assert_eq!(
            identity.inspect().unwrap(),
            IdentityInspection {
                backing: IdentityBacking::None,
                policy: IdentityPolicy::default(),
                generation: 0,
                held: false,
            }
        );
        assert_eq!(identity.fingerprint().unwrap(), None);
        assert_eq!(
            hardware.touched(),
            0,
            "nothing is asked of the hardware before a use"
        );
        assert_eq!(store.calls(), 0);

        let public_key = identity.public_key().await.unwrap();
        allow(directory.path(), Some(SoftwareFallbackTier::System));
        let touched = hardware.touched();
        let inspected = IdentityKey::kept_in(directory.path(), hardware_first(&store, &hardware))
            .inspect()
            .unwrap();
        assert_eq!(
            inspected.backing,
            IdentityBacking::Hardware {
                backend: "TPM 2.0",
                fingerprint: fingerprint(&public_key),
            }
        );
        assert_eq!(
            inspected.policy.allow_software,
            Some(SoftwareFallbackTier::System)
        );
        assert!(!inspected.held);
        assert!(identity.inspect().unwrap().held);
        assert_eq!(hardware.touched(), touched);

        let kept = KeyPair::generate().unwrap().serialize_der();
        let unmarked = key_file_with_no_marker(&kept);
        let identity = IdentityKey::kept_in(unmarked.path(), hardware_first(&store, &hardware));
        assert_eq!(
            identity.inspect().unwrap().backing,
            IdentityBacking::Software {
                tier: SoftwareFallbackTier::File,
                fingerprint: fingerprint(&public_key_of(&kept)),
            }
        );
        identity.public_key().await.unwrap();
        assert_eq!(
            identity.inspect().unwrap().backing,
            IdentityBacking::Software {
                tier: SoftwareFallbackTier::System,
                fingerprint: fingerprint(&public_key_of(&kept)),
            }
        );
        assert_eq!(hardware.touched(), touched);
    }
}
