//! Where a revocable secret — a Forge token (ADR-0109) — is kept: the
//! platform credential store where it answers, and otherwise an owner-only
//! file under the data directory, saying which.

use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::anyhow;
use zeroize::Zeroizing;

use super::{
    BoundedStore, ItemId, NoSecretStore, PLATFORM_STORE, SecretNamespace, SecretStore,
    StoreUnavailable, Stored, platform_secret_store,
};

/// The folder of a data directory a [`PrivateFileStore`] keeps its
/// namespaces' folders in.
const PRIVATE_FILES: &str = "secrets";

/// Owner-only files under a data directory, one per item, as a
/// [`SecretStore`]: `secrets/<namespace>/<item>`, each file and both folders
/// kept to the current user — mode `0o600` and `0o700` on Unix, a protected
/// DACL naming the current user alone on Windows — and each file replaced
/// whole or not at all, as [`shaman_private_files`] keeps it. Anything the
/// user runs can read them, and they travel with the data directory.
pub(crate) struct PrivateFileStore {
    /// The folder of the namespace's items.
    directory: PathBuf,
}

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
/// A get reads the private file first: an item put in a private file is
/// newer than whatever the platform store keeps as it, since a put the
/// platform store takes goes on to delete the file and fails where it
/// cannot. So once a put answers `Ok`, nothing stale shadows what it kept;
/// and once one fails — or a crash cuts one short — the item reads as it did
/// before, the private file it was kept in, replaced whole or not at all,
/// still read first. An item deleted is taken out of both; where the
/// platform store does not answer, an item it may keep is left there,
/// under an id nothing names once its caller forgets it, as it must: a
/// secret store must not refuse to forget a token on a machine whose
/// keyring never answers. So an item, once deleted, is never put again: a
/// new secret is a new [`ItemId`].
pub(crate) struct FallbackSecretStore {
    platform: Arc<dyn SecretStore>,
    /// The private files: a [`PrivateFileStore`], but in tests.
    files: Arc<dyn SecretStore>,
}

impl FallbackSecretStore {
    /// Items kept in `platform` where it answers, and in `files` where not.
    pub(crate) fn new(platform: Arc<dyn SecretStore>, files: PrivateFileStore) -> Self {
        Self {
            platform,
            files: Arc::new(files),
        }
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
        let platform: Arc<dyn SecretStore> = if crate::runtime::this_build_ships() {
            Arc::new(BoundedStore::new(platform_secret_store(namespace), timeout))
        } else {
            Arc::new(NoSecretStore)
        };
        Self::new(platform, PrivateFileStore::in_data_dir(data_dir, namespace))
    }

    /// Keeps `bytes` as the item `item`, labelled `label`, in the platform
    /// credential store where it answers and otherwise in a private file,
    /// replacing whatever the file held whole or not at all: which it was
    /// kept in. Where the platform store keeps it, the private file an
    /// earlier put left is deleted, and the put fails where it cannot be, so
    /// the file, read first, still holds the item as it was.
    pub(crate) fn put(
        &self,
        item: &ItemId,
        label: &str,
        bytes: &[u8],
    ) -> Result<SecretStorageTier, StoreUnavailable> {
        match self.platform.put(item, label, bytes) {
            Ok(()) => {
                // A private file is read before the platform store, so one
                // an earlier put left would shadow what it now keeps.
                self.files.delete(item).map_err(|stuck| {
                    StoreUnavailable(anyhow!(
                        "{PLATFORM_STORE} kept it, but the private file it was kept in before \
                         could not be deleted, and still holds it as it was: {stuck:#}"
                    ))
                })?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret_store::{BoundedStore, FakeSecretStore};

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

    /// Private files that keep and give back as a [`PrivateFileStore`]
    /// does, and delete nothing, as one in a folder the user cannot write
    /// to.
    struct Undeletable(PrivateFileStore);

    impl SecretStore for Undeletable {
        fn put(&self, item: &ItemId, label: &str, bytes: &[u8]) -> Result<(), StoreUnavailable> {
            self.0.put(item, label, bytes)
        }

        fn get(&self, item: &ItemId) -> Result<Stored, StoreUnavailable> {
            self.0.get(item)
        }

        fn delete(&self, _item: &ItemId) -> Result<(), StoreUnavailable> {
            Err(anyhow!("permission denied").into())
        }
    }

    /// A put the platform store takes, where the private file an earlier
    /// put left cannot be deleted, fails, and the item reads as it did: the
    /// file, read first, never shadows a put that answered `Ok`.
    #[test]
    fn a_put_whose_older_private_file_cannot_be_deleted_fails_and_leaves_the_item_as_it_was() {
        let platform = Arc::new(FakeSecretStore::default());
        let data_dir = tempfile::tempdir().unwrap();
        let store = FallbackSecretStore {
            platform: platform.clone(),
            files: Arc::new(Undeletable(PrivateFileStore::in_data_dir(
                data_dir.path(),
                SecretNamespace::GithubToken,
            ))),
        };
        let item = ItemId::random();
        platform.set_available(false);
        store.put(&item, "GitHub token", b"ghp_older").unwrap();
        platform.set_available(true);

        let error = store.put(&item, "GitHub token", b"ghp_newer").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("the private file it was kept in before could not be deleted"),
            "{error}"
        );
        assert_eq!(
            kept(&store, &item),
            Some((b"ghp_older".to_vec(), SecretStorageTier::PrivateFile)),
            "the item reads as it was"
        );
    }

    /// A put falling back to the private file replaces what it held whole:
    /// the newer secret is read, never a mix, nor the older keychain copy.
    #[test]
    fn a_put_falling_back_again_replaces_its_private_file() {
        let platform = Arc::new(FakeSecretStore::default());
        let (data_dir, store) = token_store(platform.clone());
        let item = ItemId::random();
        store
            .put(&item, "GitHub token", b"ghp_in_keychain")
            .unwrap();
        platform.set_available(false);
        store.put(&item, "GitHub token", b"ghp_first_file").unwrap();
        store.put(&item, "GitHub token", b"ghp_second").unwrap();
        platform.set_available(true);

        assert_eq!(
            std::fs::read(token_file(data_dir.path(), &item)).unwrap(),
            b"ghp_second"
        );
        assert_eq!(
            kept(&store, &item),
            Some((b"ghp_second".to_vec(), SecretStorageTier::PrivateFile))
        );
    }
}
