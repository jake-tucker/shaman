//! The places Shaman keeps a secret it holds across runs: a [`SecretStore`],
//! one item at a time, each under an [`ItemId`] and a [`SecretNamespace`]
//! naming what kind of secret it is. A Server's identity key is kept in one
//! (ADRs 0050 and 0096), as are the personal access tokens a Forge Host is
//! reached with (ADR-0109).
//!
//! The platform credential store — the login keychain on macOS, Credential
//! Manager on Windows, the Secret Service on Linux — is one, reached through
//! [`platform_secret_store`]; each call to it is bounded by a
//! [`BoundedStore`], so a store that never answers counts as unavailable. A
//! [`PrivateFileStore`] keeps items in owner-only files under a data
//! directory instead. A [`FallbackSecretStore`] keeps a revocable secret in
//! the platform store where it answers, and in a private file where it does
//! not, saying which as a [`SecretStorageTier`]: what a Forge token needs, a
//! bearer credential that must be keepable on a headless Linux machine, in
//! WSL or a container, and by a build the keychain has never seen. A Server's
//! identity key never falls back so: which store it is kept in is chosen as
//! [`crate::serving::Selection`] says.

#[cfg(test)]
use std::{
    collections::HashMap,
    sync::{atomic::AtomicBool, mpsc},
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use anyhow::anyhow;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

#[cfg(any(windows, test))]
mod credential_manager_store;
#[cfg(target_os = "macos")]
mod login_keychain;
#[cfg(target_os = "macos")]
pub(crate) use login_keychain::login_keychain_unlocked;
#[cfg(target_os = "linux")]
mod secret_service_store;

/// What kind of secret a [`SecretStore`] keeps an item as, which the
/// platform credential store files it under: the service of a login keychain
/// item, the start of a Credential Manager credential's name, the
/// `application` attribute of a Secret Service item, and the folder of a
/// [`PrivateFileStore`]. Each is named once and for good: renaming one loses
/// every item kept under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SecretNamespace {
    /// A Server's identity key, and the Secure Enclave blobs that stand for
    /// one on macOS.
    ServerIdentity,
    /// A personal access token a GitHub Forge Host is reached with.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "GitHub Forge Hosts keep their tokens here from #1091"
        )
    )]
    GithubToken,
}

impl SecretNamespace {
    /// The name the platform credential store files the namespace's items
    /// under.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ServerIdentity => "ai.shaman.server-identity",
            Self::GithubToken => "ai.shaman.github-token",
        }
    }
}

impl std::fmt::Display for SecretNamespace {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The platform credential store, as its user knows it.
#[cfg(target_os = "macos")]
pub(crate) const PLATFORM_STORE: &str = "the login keychain";
#[cfg(windows)]
pub(crate) const PLATFORM_STORE: &str = "Windows Credential Manager";
#[cfg(not(any(target_os = "macos", windows)))]
pub(crate) const PLATFORM_STORE: &str = "the Secret Service keyring";

/// A place secrets are kept, item by item, each item bytes under an
/// [`ItemId`] the store gives no meaning to.
pub(crate) trait SecretStore: Send + Sync {
    /// Keeps `bytes` as the item `item`, in place of whatever it was,
    /// labelled `label` wherever the store shows its user what it keeps.
    fn put(&self, item: &ItemId, label: &str, bytes: &[u8]) -> Result<(), StoreUnavailable>;

    /// What the store keeps as the item `item`.
    fn get(&self, item: &ItemId) -> Result<Stored, StoreUnavailable>;

    /// Keeps nothing as the item `item` from now on, whether or not it kept
    /// anything until now.
    fn delete(&self, item: &ItemId) -> Result<(), StoreUnavailable>;
}

/// The id an [`SecretStore`] keeps an item under: a random UUID made with
/// the item, naming nothing else, so no two data directories share an item
/// however alike they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(transparent)]
pub(crate) struct ItemId(Uuid);

impl ItemId {
    /// An id no item has yet.
    pub(crate) fn random() -> Self {
        Self(Uuid::new_v4())
    }
}

impl std::fmt::Display for ItemId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.hyphenated().fmt(formatter)
    }
}

/// What an [`SecretStore`] keeps as an item, as it answers.
// Only the login keychain, the Secret Service and Credential Manager keep
// anything a Server asks for yet: elsewhere the platform's store is
// unavailable until Shaman keeps keys there.
#[cfg_attr(
    not(any(test, target_os = "macos", target_os = "linux", windows)),
    allow(dead_code)
)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stored {
    /// The item's bytes, wiped once dropped.
    Found(Zeroizing<Vec<u8>>),
    NoSuchItem,
}

#[cfg(test)]
impl Stored {
    /// The answer of a store keeping `bytes` as the item asked for.
    pub(crate) fn found(bytes: &[u8]) -> Self {
        Self::Found(Zeroizing::new(bytes.to_vec()))
    }
}

/// Why an [`SecretStore`] could not answer: it is locked, not running, or
/// refusing this program, it took too long, or it failed as storage may.
#[derive(Debug)]
pub(crate) struct StoreUnavailable(anyhow::Error);

impl From<anyhow::Error> for StoreUnavailable {
    fn from(error: anyhow::Error) -> Self {
        Self(error)
    }
}

impl std::fmt::Display for StoreUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, formatter)
    }
}

impl std::error::Error for StoreUnavailable {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}

/// The platform credential store of the platform this Server runs on, keeping
/// items under `namespace`: the login keychain on macOS, the Secret Service on
/// Linux, and Credential Manager on Windows. Shaman keeps nothing in any other
/// platform's store yet, so there it counts as unavailable, and a Server keeps
/// a new key in its file instead.
#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", windows)),
    allow(unused_variables)
)]
pub(crate) fn platform_secret_store(namespace: SecretNamespace) -> Arc<dyn SecretStore> {
    #[cfg(target_os = "macos")]
    return Arc::new(login_keychain::LoginKeychain::new(namespace));
    #[cfg(target_os = "linux")]
    return Arc::new(secret_service_store::SecretServiceStore::new(namespace));
    #[cfg(windows)]
    return Arc::new(credential_manager_store::CredentialManagerStore::new(
        namespace,
    ));
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    Arc::new(NoSecretStore)
}

/// A platform credential store Shaman does not use, every call to which
/// counts as unavailable.
pub(crate) struct NoSecretStore;

impl NoSecretStore {
    fn unavailable() -> StoreUnavailable {
        anyhow!("this Server keeps nothing in {PLATFORM_STORE}").into()
    }
}

impl SecretStore for NoSecretStore {
    fn put(&self, _item: &ItemId, _label: &str, _bytes: &[u8]) -> Result<(), StoreUnavailable> {
        Err(Self::unavailable())
    }

    fn get(&self, _item: &ItemId) -> Result<Stored, StoreUnavailable> {
        Err(Self::unavailable())
    }

    fn delete(&self, _item: &ItemId) -> Result<(), StoreUnavailable> {
        Err(Self::unavailable())
    }
}

/// The most calls a [`BoundedCalls`] has under way at once, given up on or
/// not: enough that a call the store never answers leaves later ones free
/// to be answered, and few enough that a store answering nothing holds no
/// more threads than this.
pub(crate) const CALLS_AT_ONCE: usize = 4;

/// Calls to a store, each given up on once it has taken longer than its
/// timeout, so a keyring asking for an unlock nobody answers, or a TPM
/// driver that has wedged, holds a Server up no longer than that.
///
/// The store's calls cannot be cut short, so each runs on a thread of its
/// own, which a call given up on leaves waiting for the store. A later call
/// starts all the same, on a thread of its own, and is answered however the
/// one given up on fares, so a call the store never answers stands in the
/// way of none after it. Only while [`CALLS_AT_ONCE`] calls have yet to
/// return does the next fail at once, starting nothing: a store that never
/// answers anything holds that many threads, however often it is asked, and
/// is asked again as they return.
pub(crate) struct BoundedCalls {
    timeout: Duration,
    /// How many calls are under way, given up on or not.
    under_way: Arc<AtomicUsize>,
}

impl BoundedCalls {
    /// Calls each given up on after `timeout`.
    pub(crate) fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            under_way: Arc::default(),
        }
    }

    /// What `call` answers of `store`, on a thread named `thread`, where it
    /// answers within the timeout and fewer than [`CALLS_AT_ONCE`] calls are
    /// under way. A call answered is over before its answer is read. What a
    /// call given up on answers once it does is handed to `abandoned`, on
    /// that thread, before the call counts as over: how something it made
    /// that nothing will use is undone. Whether a call answering as it is
    /// given up on was answered or given up on is settled one way, under one
    /// lock, so its answer is never lost to both.
    pub(crate) fn call<S, T>(
        &self,
        store: &Arc<S>,
        thread: &str,
        call: impl FnOnce(&S) -> T + Send + 'static,
        abandoned: impl FnOnce(&S, T) + Send + 'static,
    ) -> anyhow::Result<T>
    where
        S: ?Sized + Send + Sync + 'static,
        T: Send + 'static,
    {
        let started = self
            .under_way
            .try_update(Ordering::AcqRel, Ordering::Acquire, |under_way| {
                (under_way < CALLS_AT_ONCE).then_some(under_way + 1)
            });
        if started.is_err() {
            return Err(anyhow!(
                "it has yet to answer {CALLS_AT_ONCE} calls made before"
            ));
        }
        let under_way = CallUnderWay(Arc::clone(&self.under_way));
        let answer = Arc::new(Answer::<T>::default());
        let store = Arc::clone(store);
        let started = thread::Builder::new().name(thread.to_owned()).spawn({
            let answer = Arc::clone(&answer);
            move || {
                // Ends the call unanswered where `call` panics.
                let unanswered = Unanswered(Arc::clone(&answer));
                let answered = call(store.as_ref());
                let mut slot = answer.lock();
                if let Slot::GivenUp = *slot {
                    drop(slot);
                    abandoned(store.as_ref(), answered);
                    drop(under_way);
                } else {
                    drop(under_way);
                    *slot = Slot::Answered(answered);
                    answer.told.notify_all();
                    drop(slot);
                }
                drop(unanswered);
            }
        });
        if let Err(error) = started {
            return Err(anyhow::Error::from(error).context("could not start a call to it"));
        }
        let (mut slot, _) = answer
            .told
            .wait_timeout_while(answer.lock(), self.timeout, |slot| {
                matches!(slot, Slot::Waiting)
            })
            .expect("a bounded call's answer is not poisoned");
        match std::mem::replace(&mut *slot, Slot::GivenUp) {
            Slot::Answered(answered) => Ok(answered),
            Slot::Ended => Err(anyhow!("it failed without answering")),
            Slot::Waiting | Slot::GivenUp => {
                Err(anyhow!("it did not answer within {:?}", self.timeout))
            }
        }
    }
}

/// Where a bounded call's answer is handed from its thread to its caller.
struct Answer<T> {
    slot: Mutex<Slot<T>>,
    told: Condvar,
}

impl<T> Default for Answer<T> {
    fn default() -> Self {
        Self {
            slot: Mutex::new(Slot::Waiting),
            told: Condvar::new(),
        }
    }
}

impl<T> Answer<T> {
    fn lock(&self) -> MutexGuard<'_, Slot<T>> {
        self.slot
            .lock()
            .expect("a bounded call's answer is not poisoned")
    }
}

/// How a bounded call's answer stands.
enum Slot<T> {
    /// Neither answered nor given up on.
    Waiting,
    Answered(T),
    /// Given up on by its caller, or read: anything answered from now on is
    /// abandoned.
    GivenUp,
    /// Its thread ended without answering.
    Ended,
}

/// Ends a bounded call unanswered, where its thread ends before answering.
struct Unanswered<T>(Arc<Answer<T>>);

impl<T> Drop for Unanswered<T> {
    fn drop(&mut self) {
        let mut slot = self
            .0
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Slot::Waiting = *slot {
            *slot = Slot::Ended;
            self.0.told.notify_all();
        }
    }
}

/// A call to a [`BoundedCalls`] under way, which is over once this is
/// dropped — however the call ends, or where its thread never started.
struct CallUnderWay(Arc<AtomicUsize>);

impl Drop for CallUnderWay {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// An identity store each call to which is given up on once it has taken
/// longer than its timeout, counting then as unavailable, as
/// [`BoundedCalls`] gives calls up.
pub(crate) struct BoundedStore {
    store: Arc<dyn SecretStore>,
    calls: BoundedCalls,
}

impl BoundedStore {
    /// `store`, each call to which is given up on after `timeout`.
    pub(crate) fn new(store: Arc<dyn SecretStore>, timeout: Duration) -> Self {
        Self {
            store,
            calls: BoundedCalls::new(timeout),
        }
    }

    /// What `call` answers of the store, where it answers within the
    /// timeout and fewer than [`CALLS_AT_ONCE`] calls are under way.
    fn call<T: Send + 'static>(
        &self,
        call: impl FnOnce(&dyn SecretStore) -> Result<T, StoreUnavailable> + Send + 'static,
    ) -> Result<T, StoreUnavailable> {
        self.calls
            .call(
                &self.store,
                "shaman-secret-store",
                move |store| call(store),
                |_, _| {},
            )
            .map_err(StoreUnavailable::from)?
    }
}

impl SecretStore for BoundedStore {
    fn put(&self, item: &ItemId, label: &str, bytes: &[u8]) -> Result<(), StoreUnavailable> {
        let (item, label) = (*item, label.to_owned());
        // Wiped once the call is over, given up on or not.
        let bytes = Zeroizing::new(bytes.to_vec());
        self.call(move |store| store.put(&item, &label, &bytes))
    }

    fn get(&self, item: &ItemId) -> Result<Stored, StoreUnavailable> {
        let item = *item;
        self.call(move |store| store.get(&item))
    }

    fn delete(&self, item: &ItemId) -> Result<(), StoreUnavailable> {
        let item = *item;
        self.call(move |store| store.delete(&item))
    }
}

/// The folder of a data directory a [`PrivateFileStore`] keeps its
/// namespaces' folders in.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "GitHub Forge Hosts keep their tokens here from #1091"
    )
)]
const PRIVATE_FILES: &str = "secrets";

/// Owner-only files under a data directory, one per item, as a
/// [`SecretStore`]: `secrets/<namespace>/<item>`, each file and both folders
/// kept to the current user — mode `0o600` and `0o700` on Unix, a protected
/// DACL naming the current user alone on Windows — and each file replaced
/// whole or not at all, as [`shaman_private_files`] keeps it. Anything the
/// user runs can read them, and they travel with the data directory.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "GitHub Forge Hosts keep their tokens here from #1091"
    )
)]
pub(crate) struct PrivateFileStore {
    /// The folder of the namespace's items.
    directory: PathBuf,
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "GitHub Forge Hosts keep their tokens here from #1091"
    )
)]
impl PrivateFileStore {
    /// The private files under `data_dir` keeping `namespace`'s items.
    pub(crate) fn in_data_dir(data_dir: &Path, namespace: SecretNamespace) -> Self {
        Self {
            directory: data_dir.join(PRIVATE_FILES).join(namespace.as_str()),
        }
    }

    /// The file the item `item` is kept in.
    fn file_of(&self, item: &ItemId) -> PathBuf {
        self.directory.join(item.to_string())
    }

    /// The namespace's folder, made where it is not yet, and kept to the
    /// current user with the folder it is in.
    fn protected_directory(&self) -> anyhow::Result<&Path> {
        std::fs::create_dir_all(&self.directory)
            .map_err(|error| anyhow!("could not make {:?}: {error}", self.directory))?;
        if let Some(parent) = self.directory.parent() {
            crate::runtime::protect_current_user_directory(parent)?;
        }
        crate::runtime::protect_current_user_directory(&self.directory)?;
        Ok(&self.directory)
    }
}

impl SecretStore for PrivateFileStore {
    /// Keeps `bytes` in the item's file; the label is the store's user's
    /// alone to see, and a file shows its user none.
    fn put(&self, item: &ItemId, _label: &str, bytes: &[u8]) -> Result<(), StoreUnavailable> {
        self.protected_directory()?;
        crate::runtime::replace_private_file(&self.file_of(item), bytes)?;
        Ok(())
    }

    fn get(&self, item: &ItemId) -> Result<Stored, StoreUnavailable> {
        let file = self.file_of(item);
        match std::fs::read(&file) {
            Ok(bytes) => Ok(Stored::Found(Zeroizing::new(bytes))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Stored::NoSuchItem),
            Err(error) => Err(anyhow!("could not read {file:?}: {error}").into()),
        }
    }

    fn delete(&self, item: &ItemId) -> Result<(), StoreUnavailable> {
        let file = self.file_of(item);
        match std::fs::remove_file(&file) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(anyhow!("could not delete {file:?}: {error}").into())
            }
            _ => Ok(()),
        }
    }
}

/// Where a [`FallbackSecretStore`] keeps a secret: what Settings badges a
/// Forge token with.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "GitHub Forge Hosts keep their tokens here from #1091"
    )
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SecretStorageTier {
    /// The platform credential store: the login keychain, Credential
    /// Manager, or the Secret Service.
    Keychain,
    /// An owner-only file under the data directory, where the platform
    /// credential store did not answer.
    PrivateFile,
}

/// A secret a [`FallbackSecretStore`] keeps, and where.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "GitHub Forge Hosts keep their tokens here from #1091"
    )
)]
pub(crate) struct KeptSecret {
    /// The secret's bytes, wiped once dropped.
    pub(crate) bytes: Zeroizing<Vec<u8>>,
    pub(crate) tier: SecretStorageTier,
}

/// A revocable secret's store — a Forge token's (ADR-0109) — keeping each
/// item in the platform credential store where it answers, and otherwise in
/// a [`PrivateFileStore`] without asking anyone: a headless Linux machine,
/// WSL, a container, a locked keychain, or a build the keychain has never
/// seen still keeps its tokens, and says where it kept them.
///
/// An item put in a private file is newer than whatever the platform store
/// keeps as it — a put the platform store takes deletes the file — so a get
/// reads the file first. An item deleted is taken out of both; where the
/// platform store does not answer, an item it may keep is left there,
/// under an id nothing names once its caller forgets it, as it must: a
/// secret store must not refuse to forget a token on a machine whose
/// keyring never answers. So an item, once deleted, is never put again: a
/// new secret is a new [`ItemId`].
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "GitHub Forge Hosts keep their tokens here from #1091"
    )
)]
pub(crate) struct FallbackSecretStore {
    platform: Arc<dyn SecretStore>,
    files: PrivateFileStore,
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "GitHub Forge Hosts keep their tokens here from #1091"
    )
)]
impl FallbackSecretStore {
    /// Items kept in `platform` where it answers, and in `files` where not.
    pub(crate) fn new(platform: Arc<dyn SecretStore>, files: PrivateFileStore) -> Self {
        Self { platform, files }
    }

    /// The store this build keeps `namespace`'s items in, under `data_dir`:
    /// as it ships, the platform credential store first, each call to it
    /// given up on after `timeout`; a debug build, or one Cargo runs — every
    /// test's — keeps them in private files alone, as it keeps a Server's
    /// identity key in a file, never asking the platform store of the
    /// machine it runs on, which has never seen it and would ask its user.
    pub(crate) fn for_this_build(
        namespace: SecretNamespace,
        data_dir: &Path,
        timeout: Duration,
    ) -> Self {
        let platform: Arc<dyn SecretStore> = if crate::serving::this_build_ships() {
            Arc::new(BoundedStore::new(platform_secret_store(namespace), timeout))
        } else {
            Arc::new(NoSecretStore)
        };
        Self::new(platform, PrivateFileStore::in_data_dir(data_dir, namespace))
    }

    /// Keeps `bytes` as the item `item`, labelled `label`, in the platform
    /// credential store where it answers and otherwise in a private file:
    /// which it was kept in.
    pub(crate) fn put(
        &self,
        item: &ItemId,
        label: &str,
        bytes: &[u8],
    ) -> Result<SecretStorageTier, StoreUnavailable> {
        match self.platform.put(item, label, bytes) {
            Ok(()) => {
                // A file kept while the platform store did not answer would
                // be read before what it now keeps.
                self.files.delete(item)?;
                Ok(SecretStorageTier::Keychain)
            }
            Err(unavailable) => {
                tracing::info!(
                    "kept the item {item} in a private file, as {PLATFORM_STORE} did not keep it: \
                     {unavailable:#}"
                );
                self.files.put(item, label, bytes).map_err(|refused| {
                    StoreUnavailable(anyhow!(
                        "neither {PLATFORM_STORE} nor a private file kept it: {unavailable:#}; \
                         {refused:#}"
                    ))
                })?;
                Ok(SecretStorageTier::PrivateFile)
            }
        }
    }

    /// What is kept as the item `item`, and where, or `None` where nothing
    /// is. Where no private file keeps it and the platform credential store
    /// does not answer, it may keep it yet, so that is unavailable, never
    /// `None`.
    pub(crate) fn get(&self, item: &ItemId) -> Result<Option<KeptSecret>, StoreUnavailable> {
        let kept = |bytes, tier| Some(KeptSecret { bytes, tier });
        if let Stored::Found(bytes) = self.files.get(item)? {
            return Ok(kept(bytes, SecretStorageTier::PrivateFile));
        }
        Ok(match self.platform.get(item)? {
            Stored::Found(bytes) => kept(bytes, SecretStorageTier::Keychain),
            Stored::NoSuchItem => None,
        })
    }

    /// Keeps nothing as the item `item` from now on, in a private file or,
    /// where it answers, the platform credential store.
    pub(crate) fn delete(&self, item: &ItemId) -> Result<(), StoreUnavailable> {
        self.files.delete(item)?;
        if let Err(unanswered) = self.platform.delete(item) {
            tracing::warn!(
                "{PLATFORM_STORE} did not answer as the item {item} was deleted, and may keep it \
                 yet: {unanswered:#}"
            );
        }
        Ok(())
    }
}

/// Each item a [`FakeSecretStore`] keeps, by its label and bytes.
#[cfg(test)]
type FakeItems = HashMap<ItemId, (String, Vec<u8>)>;

/// An identity store held in memory for tests, which can be made to answer
/// as a store that is unavailable would, or not to answer at all.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct FakeSecretStore {
    items: Mutex<FakeItems>,
    unavailable: AtomicBool,
    /// Whether the store answers nothing, and what is told as that ends.
    held: (Mutex<bool>, Condvar),
    /// How many calls the store has been asked, answered or not.
    calls: AtomicUsize,
    /// What the next call waits on, where it is to wait.
    stalled: Mutex<Option<mpsc::Receiver<()>>>,
    /// How many more calls the store answers before it locks, where it is
    /// to lock.
    locking: Mutex<Option<usize>>,
    /// Whether the store keeps something other than what it is put.
    mangling: AtomicBool,
}

/// A call to a [`FakeSecretStore`] left unanswered, until this is dropped.
#[cfg(test)]
pub(crate) struct Stalled {
    _released: mpsc::Sender<()>,
}

/// A [`FakeSecretStore`] answering nothing, until this is dropped.
#[cfg(test)]
pub(crate) struct Held<'store>(&'store FakeSecretStore);

#[cfg(test)]
impl Drop for Held<'_> {
    fn drop(&mut self) {
        let (held, ended) = &self.0.held;
        *held.lock().expect("secret store hold is not poisoned") = false;
        ended.notify_all();
    }
}

#[cfg(test)]
impl FakeSecretStore {
    /// Makes the store answer as it is, or as an unavailable store would.
    pub(crate) fn set_available(&self, available: bool) {
        self.unavailable.store(!available, Ordering::SeqCst);
    }

    /// Holds every call to the store, answering none, until what this
    /// answers is dropped: as a keyring waiting on an unlock nobody answers
    /// does.
    pub(crate) fn hold(&self) -> Held<'_> {
        *self
            .held
            .0
            .lock()
            .expect("secret store hold is not poisoned") = true;
        Held(self)
    }

    /// Leaves the next call to the store unanswered until what this answers
    /// is dropped, the calls after it answered as ever: as an unlock prompt
    /// nobody answers holds up the call that brought it up, and no other.
    pub(crate) fn stall_next(&self) -> Stalled {
        let (released, release) = mpsc::channel();
        *self
            .stalled
            .lock()
            .expect("secret store stall is not poisoned") = Some(release);
        Stalled {
            _released: released,
        }
    }

    /// Answers the next `calls` calls as it is, and every one after as an
    /// unavailable store would until made available again: as a keyring
    /// that locks partway through what it is asked does.
    pub(crate) fn lock_after(&self, calls: usize) {
        *self
            .locking
            .lock()
            .expect("secret store lock is not poisoned") = Some(calls);
    }

    /// Makes the store keep something other than what it is put from now
    /// on, as a store that mangles what it keeps does.
    pub(crate) fn mangle(&self) {
        self.mangling.store(true, Ordering::SeqCst);
    }

    /// How many calls the store has been asked, answered or not.
    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Every item the store keeps, available or not.
    pub(crate) fn contents(&self) -> HashMap<ItemId, Vec<u8>> {
        self.items
            .lock()
            .expect("secret store lock is not poisoned")
            .iter()
            .map(|(item, (_, bytes))| (*item, bytes.clone()))
            .collect()
    }

    /// What the item `item` is labelled, where the store keeps it.
    pub(crate) fn label(&self, item: &ItemId) -> Option<String> {
        self.items
            .lock()
            .expect("secret store lock is not poisoned")
            .get(item)
            .map(|(label, _)| label.clone())
    }

    /// The items the store keeps, once it answers, while it is available.
    fn answering(&self) -> Result<MutexGuard<'_, FakeItems>, StoreUnavailable> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let stalled = self
            .stalled
            .lock()
            .expect("secret store stall is not poisoned")
            .take();
        if let Some(stalled) = stalled {
            let _ = stalled.recv();
        }
        let (held, ended) = &self.held;
        drop(
            ended
                .wait_while(
                    held.lock().expect("secret store hold is not poisoned"),
                    |held| *held,
                )
                .expect("secret store hold is not poisoned"),
        );
        {
            let mut locking = self
                .locking
                .lock()
                .expect("secret store lock is not poisoned");
            match locking.as_mut() {
                Some(0) => {
                    self.set_available(false);
                    *locking = None;
                }
                Some(left) => *left -= 1,
                None => {}
            }
        }
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(anyhow!("the secret store is unavailable").into());
        }
        Ok(self
            .items
            .lock()
            .expect("secret store lock is not poisoned"))
    }
}

#[cfg(test)]
impl SecretStore for FakeSecretStore {
    fn put(&self, item: &ItemId, label: &str, bytes: &[u8]) -> Result<(), StoreUnavailable> {
        let mut items = self.answering()?;
        let kept = if self.mangling.load(Ordering::SeqCst) {
            bytes.iter().map(|byte| !byte).collect()
        } else {
            bytes.to_vec()
        };
        items.insert(*item, (label.to_owned(), kept));
        Ok(())
    }

    fn get(&self, item: &ItemId) -> Result<Stored, StoreUnavailable> {
        Ok(match self.answering()?.get(item) {
            Some((_, bytes)) => Stored::found(bytes),
            None => Stored::NoSuchItem,
        })
    }

    fn delete(&self, item: &ItemId) -> Result<(), StoreUnavailable> {
        self.answering()?.remove(item);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fake_store_keeps_items_apart_and_answers_nothing_while_unavailable() {
        let store = FakeSecretStore::default();
        let (first, second) = (ItemId::random(), ItemId::random());
        store.put(&first, "label", b"first").unwrap();
        assert_eq!(store.get(&second).unwrap(), Stored::NoSuchItem);

        store.set_available(false);
        assert!(store.get(&first).is_err());
        assert!(store.put(&second, "label", b"second").is_err());
        assert!(store.delete(&first).is_err());

        store.set_available(true);
        assert_eq!(store.get(&first).unwrap(), Stored::found(b"first"));
        assert_eq!(store.get(&second).unwrap(), Stored::NoSuchItem);
        store.delete(&first).unwrap();
        assert_eq!(store.get(&first).unwrap(), Stored::NoSuchItem);
    }

    /// The fake store can lock partway through what it is asked, and can
    /// keep something other than what it is put.
    #[test]
    fn the_fake_store_locks_after_so_many_calls_and_mangles_what_it_is_put() {
        let store = FakeSecretStore::default();
        let item = ItemId::random();
        store.lock_after(1);
        store.put(&item, "label", b"kept").unwrap();
        assert!(store.get(&item).is_err());
        assert!(store.get(&item).is_err());
        store.set_available(true);
        assert_eq!(store.get(&item).unwrap(), Stored::found(b"kept"));

        store.mangle();
        store.put(&item, "label", b"kept").unwrap();
        let Stored::Found(kept) = store.get(&item).unwrap() else {
            panic!("the store keeps the item");
        };
        assert_ne!(kept.as_slice(), b"kept");
    }

    /// A bounded store answers as the store it bounds does, while that
    /// answers in time.
    #[test]
    fn a_bounded_store_answers_as_its_store_does() {
        let fake = Arc::new(FakeSecretStore::default());
        let store = BoundedStore::new(fake.clone(), Duration::from_secs(10));
        let item = ItemId::random();

        store.put(&item, "label", b"kept").unwrap();
        assert_eq!(store.get(&item).unwrap(), Stored::found(b"kept"));
        store.delete(&item).unwrap();
        assert_eq!(store.get(&item).unwrap(), Stored::NoSuchItem);

        fake.set_available(false);
        assert!(store.get(&item).is_err());
    }

    /// A call the store does not answer within the timeout counts as
    /// unavailable, and stands in the way of none after it: a later call is
    /// answered though that one never returns.
    #[test]
    fn a_call_the_store_never_answers_is_given_up_on_and_stands_in_the_way_of_none() {
        let fake = Arc::new(FakeSecretStore::default());
        let store = BoundedStore::new(fake.clone(), Duration::from_millis(200));
        let item = ItemId::random();
        fake.put(&item, "label", b"kept").unwrap();

        let stalled = fake.stall_next();
        let error = store.get(&item).unwrap_err();
        assert_eq!(error.to_string(), "it did not answer within 200ms");
        assert_eq!(store.get(&item).unwrap(), Stored::found(b"kept"));
        drop(stalled);
    }

    /// A call answered is over before its answer is read; one answering
    /// just as it is given up on is either answered or handed to be undone,
    /// never lost to both, however the two fall out.
    #[test]
    fn a_call_answering_as_it_is_given_up_on_is_answered_or_undone() {
        let calls = BoundedCalls::new(Duration::from_millis(1));
        let store = Arc::new(());
        let undone = Arc::new(AtomicUsize::new(0));
        let tries = 200;
        let mut answered = 0;
        for _ in 0..tries {
            let undoing = Arc::clone(&undone);
            let called = calls.call(
                &store,
                "shaman-test-call",
                |()| thread::sleep(Duration::from_millis(1)),
                move |(), ()| {
                    undoing.fetch_add(1, Ordering::SeqCst);
                },
            );
            if called.is_ok() {
                answered += 1;
                assert_eq!(
                    calls.under_way.load(Ordering::SeqCst),
                    0,
                    "a call answered is over before its answer is read"
                );
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while calls.under_way.load(Ordering::SeqCst) > 0 {
                assert!(std::time::Instant::now() < deadline, "the call ends");
                thread::sleep(Duration::from_micros(100));
            }
        }
        assert_eq!(answered + undone.load(Ordering::SeqCst), tries);
    }

    /// While as many calls as a bounded store makes at once have yet to
    /// return, the next counts as unavailable at once, starting nothing; as
    /// they return, the store is asked again.
    #[test]
    fn a_store_answering_nothing_holds_no_more_than_so_many_calls() {
        let fake = Arc::new(FakeSecretStore::default());
        let store = BoundedStore::new(fake.clone(), Duration::from_millis(20));
        let item = ItemId::random();
        fake.put(&item, "label", b"kept").unwrap();
        let asked = fake.calls();

        let held = fake.hold();
        for _ in 0..CALLS_AT_ONCE {
            let error = store.get(&item).unwrap_err();
            assert_eq!(error.to_string(), "it did not answer within 20ms");
        }
        // Each call given up on reaches the store on its own thread, in its
        // own time.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while fake.calls() - asked < CALLS_AT_ONCE {
            assert!(
                std::time::Instant::now() < deadline,
                "the calls given up on reach the store"
            );
            thread::sleep(Duration::from_millis(1));
        }
        let error = store.get(&item).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("it has yet to answer {CALLS_AT_ONCE} calls made before")
        );
        assert_eq!(fake.calls() - asked, CALLS_AT_ONCE, "nothing more is asked");

        drop(held);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let answered = loop {
            match store.get(&item) {
                Ok(answered) => break answered,
                Err(_) if std::time::Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("the store is never asked again: {error}"),
            }
        };
        assert_eq!(answered, Stored::found(b"kept"));
    }

    /// A store keeping GitHub tokens, under a data directory of its own,
    /// over `platform` as the platform credential store.
    fn token_store(platform: Arc<dyn SecretStore>) -> (tempfile::TempDir, FallbackSecretStore) {
        let data_dir = tempfile::tempdir().unwrap();
        let store = FallbackSecretStore::new(
            platform,
            PrivateFileStore::in_data_dir(data_dir.path(), SecretNamespace::GithubToken),
        );
        (data_dir, store)
    }

    /// Where a private file keeps the GitHub token `item` under `data_dir`.
    fn token_file(data_dir: &Path, item: &ItemId) -> PathBuf {
        data_dir
            .join("secrets")
            .join("ai.shaman.github-token")
            .join(item.to_string())
    }

    /// What `store` keeps as `item`, and in which tier, where it keeps it.
    fn kept(store: &FallbackSecretStore, item: &ItemId) -> Option<(Vec<u8>, SecretStorageTier)> {
        store.get(item).unwrap().map(|kept| {
            // Wiped once dropped.
            let bytes: Zeroizing<Vec<u8>> = kept.bytes;
            (bytes.to_vec(), kept.tier)
        })
    }

    /// Each namespace names the platform store's items for good.
    #[test]
    fn each_namespace_is_named_for_good() {
        assert_eq!(
            SecretNamespace::ServerIdentity.as_str(),
            "ai.shaman.server-identity"
        );
        assert_eq!(
            SecretNamespace::GithubToken.as_str(),
            "ai.shaman.github-token"
        );
    }

    /// A token is kept in the platform credential store where it answers,
    /// and no private file is written; deleting it takes it out.
    #[test]
    fn a_token_is_kept_in_the_platform_store_where_it_answers() {
        let platform = Arc::new(FakeSecretStore::default());
        let (data_dir, store) = token_store(platform.clone());
        let item = ItemId::random();

        let tier = store.put(&item, "GitHub token", b"ghp_kept").unwrap();
        assert_eq!(tier, SecretStorageTier::Keychain);
        assert_eq!(platform.contents()[&item], b"ghp_kept");
        assert_eq!(platform.label(&item).as_deref(), Some("GitHub token"));
        assert!(!token_file(data_dir.path(), &item).exists());
        assert_eq!(
            kept(&store, &item),
            Some((b"ghp_kept".to_vec(), SecretStorageTier::Keychain))
        );

        store.delete(&item).unwrap();
        assert!(platform.contents().is_empty());
        assert_eq!(kept(&store, &item), None);
        store.delete(&item).unwrap();
    }

    /// Where the platform credential store is unavailable — a headless
    /// Linux machine, WSL, a container, a locked keychain — a token is kept
    /// in a file only its owner reads, under the data directory, and said
    /// to be.
    #[test]
    fn a_token_falls_back_to_a_private_file_where_the_platform_store_is_unavailable() {
        let platform = Arc::new(FakeSecretStore::default());
        platform.set_available(false);
        let (data_dir, store) = token_store(platform.clone());
        let item = ItemId::random();

        let tier = store.put(&item, "GitHub token", b"ghp_filed").unwrap();
        assert_eq!(tier, SecretStorageTier::PrivateFile);
        let file = token_file(data_dir.path(), &item);
        assert_eq!(std::fs::read(&file).unwrap(), b"ghp_filed");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&file), 0o600, "the file is its owner's alone");
            assert_eq!(mode(file.parent().unwrap()), 0o700);
            assert_eq!(mode(file.parent().unwrap().parent().unwrap()), 0o700);
        }
        assert_eq!(
            kept(&store, &item),
            Some((b"ghp_filed".to_vec(), SecretStorageTier::PrivateFile))
        );

        store.delete(&item).unwrap();
        assert!(!file.exists());
        platform.set_available(true);
        assert_eq!(kept(&store, &item), None);
    }

    /// A token put again once the platform credential store answers moves
    /// out of its private file and into the store.
    #[test]
    fn a_token_put_again_once_the_platform_store_answers_leaves_its_private_file() {
        let platform = Arc::new(FakeSecretStore::default());
        let (data_dir, store) = token_store(platform.clone());
        let item = ItemId::random();

        platform.set_available(false);
        store.put(&item, "GitHub token", b"ghp_first").unwrap();
        platform.set_available(true);
        let tier = store.put(&item, "GitHub token", b"ghp_second").unwrap();

        assert_eq!(tier, SecretStorageTier::Keychain);
        assert!(!token_file(data_dir.path(), &item).exists());
        assert_eq!(
            kept(&store, &item),
            Some((b"ghp_second".to_vec(), SecretStorageTier::Keychain))
        );
    }

    /// A token put while the platform credential store was unavailable is
    /// the one got back once it answers again, not the older one it keeps.
    #[test]
    fn a_token_kept_in_a_private_file_is_newer_than_the_platform_stores() {
        let platform = Arc::new(FakeSecretStore::default());
        let (_data_dir, store) = token_store(platform.clone());
        let item = ItemId::random();

        store.put(&item, "GitHub token", b"ghp_older").unwrap();
        platform.set_available(false);
        store.put(&item, "GitHub token", b"ghp_newer").unwrap();
        platform.set_available(true);

        assert_eq!(
            kept(&store, &item),
            Some((b"ghp_newer".to_vec(), SecretStorageTier::PrivateFile))
        );
        store.delete(&item).unwrap();
        assert!(platform.contents().is_empty());
        assert_eq!(kept(&store, &item), None);
    }

    /// A token the platform credential store may keep is never said to be
    /// missing while the store does not answer.
    #[test]
    fn a_token_is_not_missing_while_the_platform_store_may_keep_it() {
        let platform = Arc::new(FakeSecretStore::default());
        let (_data_dir, store) = token_store(platform.clone());
        let item = ItemId::random();
        store.put(&item, "GitHub token", b"ghp_kept").unwrap();

        platform.set_available(false);
        assert!(store.get(&item).is_err());
        platform.set_available(true);
        assert_eq!(
            kept(&store, &item),
            Some((b"ghp_kept".to_vec(), SecretStorageTier::Keychain))
        );
    }

    /// A platform credential store that never answers — a keyring waiting
    /// on an unlock nobody answers — is given up on at its timeout, and the
    /// token kept in a private file.
    #[test]
    fn a_platform_store_that_never_answers_falls_back_at_its_timeout() {
        let platform = Arc::new(FakeSecretStore::default());
        let (_data_dir, store) = token_store(Arc::new(BoundedStore::new(
            platform.clone(),
            Duration::from_millis(20),
        )));
        let item = ItemId::random();

        let held = platform.hold();
        let tier = store.put(&item, "GitHub token", b"ghp_filed").unwrap();
        assert_eq!(tier, SecretStorageTier::PrivateFile);
        assert_eq!(
            kept(&store, &item),
            Some((b"ghp_filed".to_vec(), SecretStorageTier::PrivateFile))
        );
        drop(held);
    }

    /// Each namespace keeps its private files apart from every other's.
    #[test]
    fn each_namespace_keeps_its_private_files_apart() {
        let data_dir = tempfile::tempdir().unwrap();
        let tokens = PrivateFileStore::in_data_dir(data_dir.path(), SecretNamespace::GithubToken);
        let identities =
            PrivateFileStore::in_data_dir(data_dir.path(), SecretNamespace::ServerIdentity);
        let item = ItemId::random();

        tokens.put(&item, "GitHub token", b"ghp_kept").unwrap();
        assert_eq!(identities.get(&item).unwrap(), Stored::NoSuchItem);
        identities.delete(&item).unwrap();
        assert_eq!(tokens.get(&item).unwrap(), Stored::found(b"ghp_kept"));
    }

    /// A build Cargo runs, as every test is, keeps its tokens in private
    /// files and never asks the platform credential store of the machine it
    /// runs on, which would prompt the developer running it.
    #[test]
    fn a_build_cargo_runs_keeps_tokens_in_private_files_alone() {
        let data_dir = tempfile::tempdir().unwrap();
        let store = FallbackSecretStore::for_this_build(
            SecretNamespace::GithubToken,
            data_dir.path(),
            Duration::from_secs(5),
        );
        let item = ItemId::random();

        let tier = store.put(&item, "GitHub token", b"ghp_filed").unwrap();
        assert_eq!(tier, SecretStorageTier::PrivateFile);
        assert!(token_file(data_dir.path(), &item).exists());
        store.delete(&item).unwrap();
    }
}
