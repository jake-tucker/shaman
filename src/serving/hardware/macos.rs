//! This Mac's Secure Enclave, as a Server keeps its identity key in it
//! (ADR-0096, ADR-0097): the key is made in the chip and never leaves it,
//! and the opaque blob that names it, which only this chip can use, is kept
//! in the login keychain, through the [`IdentityStore`] a Server is given,
//! as the item its marker names.
//!
//! The chip is reached through `shaman-macos-enclave`, a small Swift library
//! over CryptoKit, on macOS alone; everywhere else an [`Enclave`] stands in
//! for it, so what the store makes of the chip's answers, and of the
//! keychain's, is tested on every platform.

use std::sync::Arc;

use anyhow::anyhow;

use super::{
    HardwareCause, HardwareError, HardwareKeyRef, HardwareKeyStore, HardwareProbe, HardwareSigning,
    PermanentLossReason, SECURE_ENCLAVE,
    signer::{HandleFailure, HardwareSigner, SigningHandle},
};
use crate::{
    serving::identity_store::{IdentityStore, ItemId, StoreUnavailable, Stored},
    signer::IdentitySigner,
};

/// The Secure Enclave, as the store asks it: whether it is there, to make
/// a key, and to open one from its blob.
pub(crate) trait Enclave: Send + Sync + 'static {
    /// A key opened from its blob.
    type Key: EnclaveKey;

    /// Whether this Mac has a Secure Enclave: asks nothing of it.
    fn is_available(&self) -> bool;

    /// A new key: its opaque blob, and its DER SubjectPublicKeyInfo.
    fn create(&self) -> Result<(Vec<u8>, Vec<u8>), EnclaveFailure>;

    /// The key `blob` names. A blob another Mac's chip made may open, and be
    /// refused only as it first signs.
    fn open(&self, blob: &[u8]) -> Result<Self::Key, EnclaveFailure>;
}

/// A key the Secure Enclave opened from its blob.
pub(crate) trait EnclaveKey: Send + 'static {
    /// The key, as a DER SubjectPublicKeyInfo.
    fn public_key(&self) -> Vec<u8>;

    /// The key's ASN.1 DER ECDSA signature over the SHA-256 digest of
    /// `message`.
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, EnclaveFailure>;
}

/// Why the Secure Enclave did not do as asked: by kind, and as it said.
#[derive(Debug)]
pub(crate) struct EnclaveFailure {
    pub(crate) kind: EnclaveFailureKind,
    pub(crate) said: String,
}

/// What kind of failure an [`EnclaveFailure`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnclaveFailureKind {
    /// This Mac has no Secure Enclave.
    Unavailable,
    /// The chip refuses the key for good (`CryptoTokenKit` `-3`, `-10`, or
    /// the Apple Keystore's refusal).
    PermanentChipRefusal,
    /// The chip asks for this Mac to be unlocked first (`CryptoTokenKit`
    /// `-9`).
    AuthOrLock,
    /// It failed otherwise.
    Other,
}

impl EnclaveFailure {
    /// The hardware error it is.
    fn hardware_error(self) -> HardwareError {
        match self.kind {
            EnclaveFailureKind::Unavailable => HardwareError::Unavailable(no_enclave()),
            EnclaveFailureKind::PermanentChipRefusal => {
                tracing::warn!("the Secure Enclave refuses the key for good: {}", self.said);
                HardwareError::PermanentRefusal(PermanentLossReason::MacosChipRefusal)
            }
            EnclaveFailureKind::AuthOrLock => {
                tracing::warn!(
                    "the Secure Enclave asks for this Mac to be unlocked: {}",
                    self.said
                );
                HardwareError::FixableBlock(HardwareCause::MacosEnclaveAuthLocked)
            }
            EnclaveFailureKind::Other => {
                HardwareError::Transient(anyhow!("the Secure Enclave failed: {}", self.said))
            }
        }
    }
}

/// Why no key can be kept on a Mac with no Secure Enclave.
fn no_enclave() -> HardwareCause {
    HardwareCause::NoHardware("CryptoKit finds none on this Mac".to_owned())
}

/// Whether the login keychain is there and unlocked, as a probe asks it,
/// without asking its user anything: why not, where it is not.
pub(crate) type KeychainUnlocked = Arc<dyn Fn() -> Result<(), StoreUnavailable> + Send + Sync>;

/// This Mac's Secure Enclave, each key's blob kept in the login keychain:
/// the hardware a Server on macOS keeps its identity key in.
pub(crate) struct MacosSecureEnclaveKeyStore<E: Enclave> {
    enclave: Arc<E>,
    /// Where each key's blob is kept, as the item its key ref names.
    blobs: Arc<dyn IdentityStore>,
    keychain_unlocked: KeychainUnlocked,
    signing: HardwareSigning,
}

impl<E: Enclave> MacosSecureEnclaveKeyStore<E> {
    /// The Secure Enclave `enclave`, each key's blob kept in `blobs`, which
    /// `keychain_unlocked` says is unlocked or not, its keys signing as
    /// `signing` says.
    pub(crate) fn new(
        enclave: E,
        blobs: Arc<dyn IdentityStore>,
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

    /// What signs with the key `blob` names, opened on its signing thread.
    fn signer(&self, blob: Vec<u8>) -> Result<HardwareSigner, HardwareError> {
        let enclave = Arc::clone(&self.enclave);
        HardwareSigner::spawn(
            move || {
                let key = enclave
                    .open(&blob)
                    .map_err(EnclaveFailure::hardware_error)?;
                Ok((key.public_key(), EnclaveHandle(key)))
            },
            self.signing,
        )
    }

    /// Keeps `blob` in the login keychain as a new item labelled `label`,
    /// and checks it gives it back as it was given: the item, or why it
    /// could not be kept, nothing left of it.
    fn keep(&self, label: &str, blob: &[u8]) -> Result<ItemId, HardwareError> {
        let item = ItemId::random();
        if let Err(refused) = self.blobs.put(&item, label, blob) {
            tracing::warn!("the login keychain could not keep a Secure Enclave key: {refused:#}");
            return Err(HardwareError::FixableBlock(
                HardwareCause::MacosKeychainLocked,
            ));
        }
        let refused = match self.blobs.get(&item) {
            Ok(Stored::Found(kept)) if kept == blob => return Ok(item),
            Ok(Stored::Found(_)) => HardwareError::Transient(anyhow!(
                "the login keychain gave back another Secure Enclave key than it was given"
            )),
            Ok(Stored::NoSuchItem) => HardwareError::Transient(anyhow!(
                "the login keychain kept nothing of the Secure Enclave key it was given"
            )),
            Err(unanswered) => {
                tracing::warn!(
                    "the login keychain did not give back the Secure Enclave key it was given: \
                     {unanswered:#}"
                );
                HardwareError::FixableBlock(HardwareCause::MacosKeychainLocked)
            }
        };
        self.delete_unkept(item);
        Err(refused)
    }

    /// Takes the item `item`, which nothing will use, out of the login
    /// keychain, or Logs that it is left.
    fn delete_unkept(&self, item: ItemId) {
        if let Err(left) = self.blobs.delete(&item) {
            tracing::warn!(
                "an item a Secure Enclave key was put in, which nothing uses, is left in the login \
                 keychain, as the item {item}: {left:#}"
            );
        }
    }
}

impl<E: Enclave> HardwareKeyStore for MacosSecureEnclaveKeyStore<E> {
    fn backend_name(&self) -> &'static str {
        SECURE_ENCLAVE
    }

    fn probe(&self) -> HardwareProbe {
        if !self.enclave.is_available() {
            return HardwareProbe::Unavailable(no_enclave());
        }
        match (self.keychain_unlocked)() {
            Ok(()) => HardwareProbe::Available,
            Err(locked) => {
                tracing::info!(
                    "the login keychain a Secure Enclave key's blob is kept in is not unlocked: \
                     {locked:#}"
                );
                HardwareProbe::FixableBlock(HardwareCause::MacosKeychainLocked)
            }
        }
    }

    fn create(&self, label: &str) -> Result<(HardwareKeyRef, IdentitySigner), HardwareError> {
        if !self.enclave.is_available() {
            return Err(HardwareError::Unavailable(no_enclave()));
        }
        let (blob, public_key) = self
            .enclave
            .create()
            .map_err(EnclaveFailure::hardware_error)?;
        let item = self.keep(label, &blob)?;
        let signed = self.signer(blob).and_then(|signer| {
            if crate::signer::Signer::public_key(&signer) != public_key {
                return Err(HardwareError::Transient(anyhow!(
                    "the Secure Enclave opened another key than it made"
                )));
            }
            IdentitySigner::new(signer).map_err(HardwareError::Transient)
        });
        match signed {
            Ok(signer) => Ok((HardwareKeyRef::MacosSecureEnclave { item }, signer)),
            Err(refused) => {
                self.delete_unkept(item);
                Err(refused)
            }
        }
    }

    fn open(&self, key_ref: &HardwareKeyRef) -> Result<IdentitySigner, HardwareError> {
        let HardwareKeyRef::MacosSecureEnclave { item } = key_ref else {
            return Err(HardwareError::PermanentRefusal(
                PermanentLossReason::PlatformMismatch,
            ));
        };
        if !self.enclave.is_available() {
            return Err(HardwareError::Unavailable(no_enclave()));
        }
        let blob = match self.blobs.get(item) {
            Ok(Stored::Found(blob)) => blob,
            // A password reset may have left the item in the login keychain
            // it renamed, so it is never given up for lost.
            Ok(Stored::NoSuchItem) => {
                return Err(HardwareError::FixableBlock(
                    HardwareCause::MacosKeychainItemMissing,
                ));
            }
            Err(unanswered) => {
                tracing::warn!(
                    "the login keychain did not give the Secure Enclave key, as the item {item}: \
                     {unanswered:#}"
                );
                return Err(HardwareError::FixableBlock(
                    HardwareCause::MacosKeychainLocked,
                ));
            }
        };
        IdentitySigner::new(self.signer(blob)?).map_err(HardwareError::Transient)
    }

    fn delete(&self, key_ref: &HardwareKeyRef) -> Result<(), HardwareError> {
        let HardwareKeyRef::MacosSecureEnclave { item } = key_ref else {
            return Err(HardwareError::PermanentRefusal(
                PermanentLossReason::PlatformMismatch,
            ));
        };
        // The chip keeps nothing of the key: the blob is all there is of it.
        self.blobs.delete(item).map_err(|left| {
            HardwareError::Transient(
                anyhow!("{left:#}").context("delete a Secure Enclave key from the login keychain"),
            )
        })
    }
}

/// A Secure Enclave key, as its signing thread holds it.
struct EnclaveHandle<K>(K);

impl<K: EnclaveKey> SigningHandle for EnclaveHandle<K> {
    fn sign(&mut self, message: &[u8]) -> Result<Vec<u8>, HandleFailure> {
        self.0
            .sign(message)
            .map_err(|failed| HandleFailure::Failed(failed.hardware_error()))
    }

    /// Never asked: the Secure Enclave never answers that a key's handle is
    /// lost.
    fn reopen(&mut self) -> Result<(), HardwareError> {
        Ok(())
    }
}

/// This Mac's own Secure Enclave, through `shaman-macos-enclave`.
#[cfg(target_os = "macos")]
pub(crate) struct SecureEnclave;

#[cfg(target_os = "macos")]
impl SecureEnclave {
    fn failure(error: shaman_macos_enclave::Error) -> EnclaveFailure {
        use shaman_macos_enclave::ErrorKind;

        EnclaveFailure {
            kind: match error.kind() {
                ErrorKind::Unavailable => EnclaveFailureKind::Unavailable,
                ErrorKind::PermanentChipRefusal => EnclaveFailureKind::PermanentChipRefusal,
                ErrorKind::AuthOrLock => EnclaveFailureKind::AuthOrLock,
                ErrorKind::Other => EnclaveFailureKind::Other,
            },
            said: error.to_string(),
        }
    }
}

#[cfg(target_os = "macos")]
impl Enclave for SecureEnclave {
    type Key = shaman_macos_enclave::Key;

    fn is_available(&self) -> bool {
        shaman_macos_enclave::is_available()
    }

    fn create(&self) -> Result<(Vec<u8>, Vec<u8>), EnclaveFailure> {
        let created = shaman_macos_enclave::create().map_err(Self::failure)?;
        Ok((created.blob, created.public_key))
    }

    fn open(&self, blob: &[u8]) -> Result<Self::Key, EnclaveFailure> {
        shaman_macos_enclave::Key::open(blob).map_err(Self::failure)
    }
}

#[cfg(target_os = "macos")]
impl EnclaveKey for shaman_macos_enclave::Key {
    fn public_key(&self) -> Vec<u8> {
        shaman_macos_enclave::Key::public_key(self).to_vec()
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, EnclaveFailure> {
        shaman_macos_enclave::Key::sign(self, message).map_err(SecureEnclave::failure)
    }
}

/// The Secure Enclave of the Mac this Server runs on, each key's blob kept
/// in the login keychain.
#[cfg(target_os = "macos")]
pub(crate) fn platform_secure_enclave(signing: HardwareSigning) -> Arc<dyn HardwareKeyStore> {
    use crate::serving::identity_store::{login_keychain_unlocked, platform_identity_store};

    Arc::new(MacosSecureEnclaveKeyStore::new(
        SecureEnclave,
        platform_identity_store(),
        Arc::new(login_keychain_unlocked),
        signing,
    ))
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use super::*;
    use crate::{
        serving::identity_store::FakeIdentityStore,
        signer::{Signer, SoftwareSigner},
    };

    /// The label a key's blob is kept under.
    const LABEL: &str = "Shaman Server identity key (hardware-backed, test channel, /data)";

    /// Bytes every blob a [`FakeEnclave`] makes starts with, naming its
    /// chip.
    const CHIP_LEN: usize = 16;

    /// A Secure Enclave held in memory for tests: each key a software key,
    /// its blob the chip's own id and the key's PKCS#8 bytes, so a blob of
    /// another chip's opens, and is refused as it first signs, as a real
    /// chip refuses another Mac's.
    struct FakeEnclave {
        chip: [u8; CHIP_LEN],
        available: AtomicBool,
        /// How the chip fails every create, open and signature, if at all.
        failing: Mutex<Option<EnclaveFailureKind>>,
        creates: AtomicUsize,
        opens: AtomicUsize,
    }

    impl Default for FakeEnclave {
        fn default() -> Self {
            Self {
                chip: *uuid::Uuid::new_v4().as_bytes(),
                available: AtomicBool::new(true),
                failing: Mutex::default(),
                creates: AtomicUsize::default(),
                opens: AtomicUsize::default(),
            }
        }
    }

    impl FakeEnclave {
        fn failure(&self) -> Result<(), EnclaveFailure> {
            match *self.failing.lock().unwrap() {
                Some(kind) => Err(EnclaveFailure {
                    kind,
                    said: format!("the fake chip fails as {kind:?}"),
                }),
                None => Ok(()),
            }
        }
    }

    /// A [`FakeEnclave`]'s key, refused where its chip is not the one that
    /// opened it.
    struct FakeKey {
        key: SoftwareSigner,
        foreign: bool,
        enclave: Arc<FakeEnclave>,
    }

    impl Enclave for Arc<FakeEnclave> {
        type Key = FakeKey;

        fn is_available(&self) -> bool {
            self.available.load(Ordering::SeqCst)
        }

        fn create(&self) -> Result<(Vec<u8>, Vec<u8>), EnclaveFailure> {
            self.creates.fetch_add(1, Ordering::SeqCst);
            self.failure()?;
            let key = rcgen::KeyPair::generate().unwrap();
            let mut blob = self.chip.to_vec();
            blob.extend(key.serialize_der());
            Ok((blob, rcgen::PublicKeyData::subject_public_key_info(&key)))
        }

        fn open(&self, blob: &[u8]) -> Result<FakeKey, EnclaveFailure> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            self.failure()?;
            let refused = || EnclaveFailure {
                kind: EnclaveFailureKind::PermanentChipRefusal,
                said: "CryptoTokenKit -3: corrupted objectID detected".to_owned(),
            };
            let (chip, key) = blob.split_at_checked(CHIP_LEN).ok_or_else(refused)?;
            Ok(FakeKey {
                key: SoftwareSigner::from_pkcs8(key).map_err(|_| refused())?,
                foreign: chip != self.chip,
                enclave: Arc::clone(self),
            })
        }
    }

    impl EnclaveKey for FakeKey {
        fn public_key(&self) -> Vec<u8> {
            Signer::public_key(&self.key)
        }

        fn sign(&self, message: &[u8]) -> Result<Vec<u8>, EnclaveFailure> {
            self.enclave.failure()?;
            if self.foreign {
                return Err(EnclaveFailure {
                    kind: EnclaveFailureKind::PermanentChipRefusal,
                    said: "CryptoTokenKit -3".to_owned(),
                });
            }
            Ok(Signer::sign(&self.key, message).unwrap())
        }
    }

    /// A store over `enclave`, its blobs kept in `blobs`, its login keychain
    /// unlocked while `unlocked` says.
    fn store_over(
        enclave: &Arc<FakeEnclave>,
        blobs: &Arc<FakeIdentityStore>,
        unlocked: &Arc<AtomicBool>,
    ) -> MacosSecureEnclaveKeyStore<Arc<FakeEnclave>> {
        let unlocked = Arc::clone(unlocked);
        MacosSecureEnclaveKeyStore::new(
            Arc::clone(enclave),
            blobs.clone(),
            Arc::new(move || {
                if unlocked.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(anyhow!("it is locked").into())
                }
            }),
            HardwareSigning {
                sign_timeout: Duration::from_secs(10),
                busy_backoff: Duration::from_millis(1),
            },
        )
    }

    /// A fake Secure Enclave, a fake login keychain, an unlocked flag, and a
    /// store over them.
    fn fixture() -> (
        Arc<FakeEnclave>,
        Arc<FakeIdentityStore>,
        Arc<AtomicBool>,
        MacosSecureEnclaveKeyStore<Arc<FakeEnclave>>,
    ) {
        let enclave = Arc::new(FakeEnclave::default());
        let blobs = Arc::new(FakeIdentityStore::default());
        let unlocked = Arc::new(AtomicBool::new(true));
        let store = store_over(&enclave, &blobs, &unlocked);
        (enclave, blobs, unlocked, store)
    }

    /// The item a key ref names.
    fn item_of(key_ref: &HardwareKeyRef) -> ItemId {
        let HardwareKeyRef::MacosSecureEnclave { item } = key_ref else {
            panic!("a Secure Enclave key ref: {key_ref:?}");
        };
        *item
    }

    /// The hardware error a signature failed with.
    fn refused(error: &anyhow::Error) -> &HardwareError {
        error
            .chain()
            .find_map(|cause| cause.downcast_ref::<HardwareError>())
            .unwrap_or_else(|| panic!("a hardware error: {error:#}"))
    }

    /// A probe finds the Secure Enclave available where the chip is there
    /// and the login keychain unlocked, blocked until it is unlocked where
    /// it is not, and unavailable on a Mac with no chip; it makes nothing,
    /// and asks the keychain for nothing it keeps.
    #[test]
    fn a_probe_finds_the_chip_and_whether_the_keychain_is_unlocked() {
        let (enclave, blobs, unlocked, store) = fixture();
        assert_eq!(store.backend_name(), "Secure Enclave");
        assert_eq!(store.probe(), HardwareProbe::Available);

        unlocked.store(false, Ordering::SeqCst);
        assert_eq!(
            store.probe(),
            HardwareProbe::FixableBlock(HardwareCause::MacosKeychainLocked)
        );

        enclave.available.store(false, Ordering::SeqCst);
        assert!(matches!(
            store.probe(),
            HardwareProbe::Unavailable(HardwareCause::NoHardware(_))
        ));
        assert_eq!(blobs.calls(), 0, "the keychain is asked for nothing");
        assert_eq!(enclave.creates.load(Ordering::SeqCst), 0);
        assert_eq!(enclave.opens.load(Ordering::SeqCst), 0);
    }

    /// A key made is kept as its blob, in the login keychain, as a new item
    /// labelled as asked, which its key ref names; what signs with it signs
    /// as the key does, and the key ref opens it again as the same key.
    #[test]
    fn a_key_made_is_kept_as_its_blob_and_opens_again() {
        let (_, blobs, _, store) = fixture();
        let (key_ref, signer) = store.create(LABEL).unwrap();
        let item = item_of(&key_ref);
        assert_eq!(blobs.contents().len(), 1);
        assert_eq!(blobs.label(&item).as_deref(), Some(LABEL));

        let nonce = [3; shaman_relay_protocol::NONCE_LEN];
        let public_key = signer.public_key().to_vec();
        let message =
            shaman_relay_protocol::proof_message("wss://relay.example", &nonce, &public_key);
        let proof = signer.sign(&message).unwrap();
        assert_eq!(
            shaman_relay_protocol::verify_proof("wss://relay.example", &public_key, &nonce, &proof),
            Ok(())
        );

        let opened = store.open(&key_ref).unwrap();
        assert_eq!(opened.public_key(), public_key);
        crate::pairing::IdentityMaterial::minted(opened).unwrap();

        let (other, _) = store.create(LABEL).unwrap();
        assert_ne!(
            item_of(&other),
            item,
            "each key is kept as an item of its own"
        );
    }

    /// A key the login keychain cannot keep, or gives back otherwise than it
    /// was given, is never answered, and nothing of it is left in the
    /// keychain; a keychain that does not answer is to be unlocked.
    #[test]
    fn a_key_the_keychain_does_not_keep_as_given_is_never_answered() {
        let (_, blobs, _, store) = fixture();
        blobs.mangle();
        assert!(matches!(
            store.create(LABEL),
            Err(HardwareError::Transient(_))
        ));
        assert!(blobs.contents().is_empty(), "nothing is left");

        let (_, blobs, _, store) = fixture();
        blobs.set_available(false);
        assert!(matches!(
            store.create(LABEL),
            Err(HardwareError::FixableBlock(
                HardwareCause::MacosKeychainLocked
            ))
        ));

        let (_, blobs, _, store) = fixture();
        // The put is answered, and the read back is not, nor the delete
        // after it: what is left is Logged.
        blobs.lock_after(1);
        assert!(matches!(
            store.create(LABEL),
            Err(HardwareError::FixableBlock(
                HardwareCause::MacosKeychainLocked
            ))
        ));
        blobs.set_available(true);
        assert_eq!(blobs.contents().len(), 1, "the delete was not answered");
    }

    /// The chip's refusals are told apart by kind: a Mac with no chip has
    /// none to keep a key in, a chip asking for this Mac to be unlocked is
    /// for its user to put right, and any other failure may pass. Nothing is
    /// left in the login keychain of a key never answered.
    #[test]
    fn the_chips_refusals_are_told_apart_by_kind() {
        let (enclave, blobs, _, store) = fixture();
        enclave.available.store(false, Ordering::SeqCst);
        assert!(matches!(
            store.create(LABEL),
            Err(HardwareError::Unavailable(HardwareCause::NoHardware(_)))
        ));
        enclave.available.store(true, Ordering::SeqCst);

        for (kind, matches) in [
            (
                EnclaveFailureKind::AuthOrLock,
                (|error: &HardwareError| {
                    matches!(
                        error,
                        HardwareError::FixableBlock(HardwareCause::MacosEnclaveAuthLocked)
                    )
                }) as fn(&HardwareError) -> bool,
            ),
            (EnclaveFailureKind::Other, |error| {
                matches!(error, HardwareError::Transient(_))
            }),
            (EnclaveFailureKind::Unavailable, |error| {
                matches!(
                    error,
                    HardwareError::Unavailable(HardwareCause::NoHardware(_))
                )
            }),
            (EnclaveFailureKind::PermanentChipRefusal, |error| {
                matches!(
                    error,
                    HardwareError::PermanentRefusal(PermanentLossReason::MacosChipRefusal)
                )
            }),
        ] {
            *enclave.failing.lock().unwrap() = Some(kind);
            let error = store.create(LABEL).err().unwrap();
            assert!(matches(&error), "{kind:?}: {error:?}");
        }
        assert!(blobs.contents().is_empty(), "nothing is left");

        *enclave.failing.lock().unwrap() = None;
        let (key_ref, signer) = store.create(LABEL).unwrap();
        *enclave.failing.lock().unwrap() = Some(EnclaveFailureKind::AuthOrLock);
        assert!(matches!(
            refused(&signer.sign(b"message").unwrap_err()),
            HardwareError::FixableBlock(HardwareCause::MacosEnclaveAuthLocked)
        ));
        assert!(matches!(
            store.open(&key_ref).err().unwrap(),
            HardwareError::FixableBlock(HardwareCause::MacosEnclaveAuthLocked)
        ));
    }

    /// An item the login keychain no longer keeps is for its user to
    /// restore, never given up for lost, as a password reset may have left
    /// it in the keychain it renamed; a keychain that does not answer is to
    /// be unlocked; and a key of another platform's hardware is refused for
    /// good.
    #[test]
    fn a_missing_item_is_for_its_user_to_restore_and_never_lost() {
        let (_, blobs, _, store) = fixture();
        let (key_ref, signer) = store.create(LABEL).unwrap();
        drop(signer);

        blobs.set_available(false);
        assert!(matches!(
            store.open(&key_ref).err().unwrap(),
            HardwareError::FixableBlock(HardwareCause::MacosKeychainLocked)
        ));
        blobs.set_available(true);

        blobs.delete(&item_of(&key_ref)).unwrap();
        assert!(matches!(
            store.open(&key_ref).err().unwrap(),
            HardwareError::FixableBlock(HardwareCause::MacosKeychainItemMissing)
        ));

        for foreign in [
            HardwareKeyRef::WindowsTpm {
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
    }

    /// A blob another Mac's chip made, as a backup restored onto this Mac
    /// brings, opens, and is refused for good as it first signs: what an
    /// identity key mints its certificate with before it is used.
    #[test]
    fn another_macs_key_is_refused_for_good_as_it_first_signs() {
        let (_, elsewhere_blobs, _, elsewhere) = fixture();
        let (made_elsewhere, _) = elsewhere.create(LABEL).unwrap();
        let Stored::Found(blob) = elsewhere_blobs.get(&item_of(&made_elsewhere)).unwrap() else {
            panic!("the other Mac keeps the blob");
        };

        let (_, blobs, _, store) = fixture();
        let item = ItemId::random();
        blobs.put(&item, LABEL, &blob).unwrap();
        let signer = store
            .open(&HardwareKeyRef::MacosSecureEnclave { item })
            .unwrap();
        let error = crate::pairing::IdentityMaterial::minted(signer)
            .err()
            .unwrap();
        assert!(matches!(
            refused(&error),
            HardwareError::PermanentRefusal(PermanentLossReason::MacosChipRefusal)
        ));

        blobs.put(&item, LABEL, b"short").unwrap();
        assert!(matches!(
            store
                .open(&HardwareKeyRef::MacosSecureEnclave { item })
                .err()
                .unwrap(),
            HardwareError::PermanentRefusal(PermanentLossReason::MacosChipRefusal)
        ));
    }

    /// Deleting a key takes its blob out of the login keychain, whether or
    /// not it kept it still; a keychain that does not answer leaves it.
    #[test]
    fn deleting_a_key_takes_its_blob_out_of_the_keychain() {
        let (_, blobs, _, store) = fixture();
        let (key_ref, signer) = store.create(LABEL).unwrap();
        drop(signer);
        blobs.set_available(false);
        assert!(matches!(
            store.delete(&key_ref),
            Err(HardwareError::Transient(_))
        ));
        blobs.set_available(true);
        store.delete(&key_ref).unwrap();
        assert!(blobs.contents().is_empty());
        store.delete(&key_ref).unwrap();
    }

    /// What runs on this Mac's own Secure Enclave. Every key is made
    /// afresh, its blob kept in a fake login keychain, so nothing outlives
    /// the test: a key whose blob is dropped is gone. CI runs these on its
    /// Apple silicon runners: `cargo nextest run --run-ignored only -E
    /// 'test(secure_enclave)'`.
    #[cfg(target_os = "macos")]
    mod on_this_mac {
        use super::*;
        use crate::{
            runtime::IdentityStoreChoice,
            serving::{IdentityKeeping, IdentityKey, Selection},
        };

        /// The store over this Mac's Secure Enclave, its blobs kept in
        /// `blobs`, the fake keychain unlocked.
        fn store_over(blobs: &Arc<FakeIdentityStore>) -> MacosSecureEnclaveKeyStore<SecureEnclave> {
            MacosSecureEnclaveKeyStore::new(
                SecureEnclave,
                blobs.clone(),
                Arc::new(|| Ok(())),
                HardwareSigning::default(),
            )
        }

        /// A key made in this Mac's Secure Enclave is kept as its blob,
        /// signs proofs that verify under it, opens again from its blob as
        /// the same key, and is gone once its blob is deleted.
        #[test]
        #[ignore = "uses this Mac's Secure Enclave"]
        fn secure_enclave_store_makes_opens_signs_and_deletes_a_key() {
            let blobs = Arc::new(FakeIdentityStore::default());
            let store = store_over(&blobs);
            assert_eq!(store.probe(), HardwareProbe::Available);

            let (key_ref, signer) = store.create(LABEL).unwrap();
            let item = item_of(&key_ref);
            assert_eq!(blobs.label(&item).as_deref(), Some(LABEL));
            let public_key = signer.public_key().to_vec();
            assert_eq!(public_key.len(), 91);
            let nonce = [5; shaman_relay_protocol::NONCE_LEN];
            let message =
                shaman_relay_protocol::proof_message("wss://relay.example", &nonce, &public_key);
            let proof = signer.sign(&message).unwrap();
            assert_eq!(
                shaman_relay_protocol::verify_proof(
                    "wss://relay.example",
                    &public_key,
                    &nonce,
                    &proof
                ),
                Ok(())
            );
            drop(signer);

            let opened = store.open(&key_ref).unwrap();
            assert_eq!(opened.public_key(), public_key);
            crate::pairing::IdentityMaterial::minted(opened).unwrap();

            store.delete(&key_ref).unwrap();
            assert!(blobs.contents().is_empty());
            assert!(matches!(
                store.open(&key_ref).err().unwrap(),
                HardwareError::FixableBlock(HardwareCause::MacosKeychainItemMissing)
            ));
        }

        /// A blob this Mac's chip did not make, as another Mac's is, is
        /// refused for good, by the time an identity key mints its
        /// certificate with it.
        #[test]
        #[ignore = "uses this Mac's Secure Enclave"]
        fn secure_enclave_store_refuses_a_blob_it_did_not_make_for_good() {
            let blobs = Arc::new(FakeIdentityStore::default());
            let store = store_over(&blobs);
            let (key_ref, signer) = store.create(LABEL).unwrap();
            drop(signer);
            let item = item_of(&key_ref);
            let Stored::Found(mut blob) = blobs.get(&item).unwrap() else {
                panic!("the blob is kept");
            };
            let middle = blob.len() / 2;
            blob[middle] ^= 0xff;
            blobs.put(&item, LABEL, &blob).unwrap();

            let refused = match store.open(&key_ref) {
                Err(refused) => refused,
                Ok(signer) => {
                    let error = crate::pairing::IdentityMaterial::minted(signer)
                        .err()
                        .expect("a mangled blob never signs");
                    let refused = super::refused(&error);
                    assert!(
                        matches!(
                            refused,
                            HardwareError::PermanentRefusal(PermanentLossReason::MacosChipRefusal)
                        ),
                        "{refused:?}"
                    );
                    return;
                }
            };
            assert!(
                matches!(
                    refused,
                    HardwareError::PermanentRefusal(PermanentLossReason::MacosChipRefusal)
                ),
                "{refused:?}"
            );
        }

        /// A Server whose identity key `SHAMAN_IDENTITY_STORE=hardware`
        /// keeps in this Mac's Secure Enclave makes it there at its first
        /// use, marks it as kept there, proves itself to a Relay by it, and
        /// finds the same key again after a restart.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[ignore = "uses this Mac's Secure Enclave"]
        async fn secure_enclave_keeps_a_servers_identity_key() {
            let directory = tempfile::tempdir().unwrap();
            let blobs = Arc::new(FakeIdentityStore::default());
            let keeping = || IdentityKeeping {
                store: Arc::new(FakeIdentityStore::default()),
                hardware: Arc::new(store_over(&blobs)),
                selection: Selection::Chosen(IdentityStoreChoice::Hardware),
                channel: "test".to_owned(),
                store_timeout: Duration::from_secs(10),
            };

            let identity = IdentityKey::kept_in(directory.path(), keeping());
            let public_key = identity.public_key().await.unwrap();
            let marker: serde_json::Value = serde_json::from_slice(
                &std::fs::read(directory.path().join("server-identity.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(marker["kept_in"], "macos_secure_enclave");
            let item: ItemId = serde_json::from_value(marker["item"].clone()).unwrap();
            assert_eq!(
                blobs.label(&item).unwrap(),
                format!(
                    "Shaman Server identity key (hardware-backed, test channel, {})",
                    directory.path().display()
                )
            );
            assert!(
                !directory.path().join("server-identity.pk8").exists(),
                "no key is kept in the data directory"
            );

            let nonce = [8; shaman_relay_protocol::NONCE_LEN];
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
            drop(identity);

            let restarted = IdentityKey::kept_in(directory.path(), keeping());
            assert_eq!(restarted.public_key().await.unwrap(), public_key);
            assert_eq!(blobs.contents().len(), 1, "no second key is made");
        }

        /// A key ref, its blob deleted from this user's real login keychain
        /// once this is dropped, however the test holding it ends.
        struct Throwaway {
            store: Arc<dyn HardwareKeyStore>,
            key_ref: HardwareKeyRef,
        }

        impl Drop for Throwaway {
            fn drop(&mut self) {
                if let Err(error) = self.store.delete(&self.key_ref) {
                    eprintln!(
                        "the throwaway Secure Enclave key {:?} is left in the login keychain: \
                         {error}",
                        self.key_ref
                    );
                }
            }
        }

        /// The hardware a Server on macOS is given makes a throwaway key in
        /// this Mac's Secure Enclave, keeps its blob in this user's real
        /// login keychain, opens and signs with it again, and deletes it. It
        /// touches the real keychain, so it runs only by hand, on a Mac
        /// whose login keychain is unlocked: `cargo nextest run --lib
        /// --run-ignored only -E 'test(the_login_keychain_keeps_a_hardware)'`.
        #[test]
        #[ignore = "touches this user's real login keychain"]
        fn the_login_keychain_keeps_a_hardware_backed_key_and_lets_it_go() {
            crate::serving::identity_store::login_keychain_unlocked()
                .expect("the login keychain is to be unlocked first, so nothing asks to unlock it");
            let store = crate::serving::platform_hardware_key_store(HardwareSigning::default());
            assert_eq!(store.probe(), HardwareProbe::Available);
            let label = format!(
                "Shaman Server identity key (hardware-backed, smoke test, {})",
                uuid::Uuid::new_v4()
            );
            let (key_ref, signer) = store.create(&label).unwrap();
            let throwaway = Throwaway {
                store: Arc::clone(&store),
                key_ref: key_ref.clone(),
            };
            let public_key = signer.public_key().to_vec();
            drop(signer);

            let opened = store.open(&key_ref).unwrap();
            assert_eq!(opened.public_key(), public_key);
            crate::pairing::IdentityMaterial::minted(opened).unwrap();

            store.delete(&key_ref).unwrap();
            assert!(matches!(
                store.open(&key_ref).err().unwrap(),
                HardwareError::FixableBlock(HardwareCause::MacosKeychainItemMissing)
            ));
            drop(throwaway);
        }
    }
}
