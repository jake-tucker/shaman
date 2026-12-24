//! What the updater keeps under `<data_dir>/updates/` (ADR-0099), private to its user: `state.json`, and beneath
//! `staged/<version>/` the one release staged at a time — its verified manifest, signatures and archive, its release
//! notes once read, and what the archive unpacked to.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use shaman_release_manifest::Version;
use uuid::Uuid;

use crate::{
    paths::create_dir_beneath,
    protocol::{
        SessionTimestamp,
        update::{InstallKind, ReleaseSummary, RollbackNotice, VerificationSummary},
    },
    runtime::{protect_current_user_directory, replace_private_file, replace_private_file_at_once},
};

/// The directory beneath a Channel's data directory the updater keeps all it keeps in.
const UPDATES: &str = "updates";
const STATE_FILE: &str = "state.json";
/// What a `state.json` that is not understood is set aside as.
const UNREADABLE_STATE_FILE: &str = "state.unreadable.json";
const STAGED: &str = "staged";
/// The handoff a Server writes for an apply helper, which the helper, or the sweep after one, removes.
pub(crate) const HANDOFF_FILE: &str = "handoff.json";

/// A release staged and verified, ready to apply.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct StagedRelease {
    pub(crate) version: Version,
    pub(crate) release: ReleaseSummary,
    pub(crate) staged_at: SessionTimestamp,
    pub(crate) checks: VerificationSummary,
    pub(crate) install_kind: InstallKind,
    /// The app bundle or folder the archive unpacked to.
    pub(crate) payload_root: PathBuf,
    /// The `shaman` in it.
    pub(crate) shaman: PathBuf,
}

/// The rollback Notice given to a Client run, which claiming it again is told it was.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct GivenNotice {
    pub(crate) notice: Uuid,
    pub(crate) claimant: Uuid,
}

/// `state.json`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub(crate) struct StoredState {
    pub(crate) last_checked_at: Option<SessionTimestamp>,
    /// A release whose update failed in a way trying it again would not mend, until a newer one or this one is
    /// installed.
    pub(crate) failed_version: Option<Version>,
    pub(crate) failed_reason: Option<String>,
    pub(crate) pending_rollback_notice: Option<RollbackNotice>,
    pub(crate) given_rollback_notice: Option<GivenNotice>,
    pub(crate) snoozed_version: Option<Version>,
    pub(crate) staged: Option<StagedRelease>,
}

impl StoredState {
    /// This state over the one `stored` before it, which it was begun without: what it says nothing of is as it was.
    pub(crate) fn over(self, stored: Self) -> Self {
        let (failed_version, failed_reason) = match self.failed_version {
            Some(_) => (self.failed_version, self.failed_reason),
            None => (stored.failed_version, stored.failed_reason),
        };
        Self {
            last_checked_at: self.last_checked_at.or(stored.last_checked_at),
            failed_version,
            failed_reason,
            pending_rollback_notice: self
                .pending_rollback_notice
                .or(stored.pending_rollback_notice),
            given_rollback_notice: self.given_rollback_notice.or(stored.given_rollback_notice),
            snoozed_version: self.snoozed_version.or(stored.snoozed_version),
            staged: self.staged.or(stored.staged),
        }
    }

    /// Lets go of what a newer running build or a newer latest release has made moot: a failed or snoozed release
    /// once the running build is at least it or a newer one is latest, and a staged release the running build has
    /// reached. Answers whether anything changed.
    pub(crate) fn clear_moot(&mut self, running: Version, latest: Option<Version>) -> bool {
        let moot =
            |version: Version| running >= version || latest.is_some_and(|latest| latest > version);
        let mut changed = false;
        if self.failed_version.is_some_and(moot) {
            self.failed_version = None;
            self.failed_reason = None;
            changed = true;
        }
        if self.snoozed_version.is_some_and(moot) {
            self.snoozed_version = None;
            changed = true;
        }
        if self
            .staged
            .as_ref()
            .is_some_and(|staged| staged.version <= running)
        {
            self.staged = None;
            changed = true;
        }
        changed
    }
}

/// What an apply helper is handed: the release it applies and what it applies it over. `shaman __apply-update
/// --handoff <path>` reads it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ApplyHandoff {
    /// This apply's own id, which what its helper leaves the Server names.
    pub apply_id: Uuid,
    pub from_version: Version,
    pub target_version: Version,
    pub install_kind: InstallKind,
    pub install_path: PathBuf,
    pub payload_root: PathBuf,
    pub staged_shaman: PathBuf,
    /// The Channel, and the directories and identity store its Server is launched with, as `__server` takes them.
    pub channel: String,
    pub state_base_dir: PathBuf,
    pub data_base_dir: PathBuf,
    pub config_dir: Option<PathBuf>,
    pub identity_store: Option<String>,
    /// The Channel's own data directory, which `updates/` is beneath.
    pub data_dir: PathBuf,
    /// The Server the helper stops and replaces, by its instance; `None` where none runs, as for `shaman update`
    /// standing alone, which starts none.
    pub server_instance: Option<Uuid>,
    /// The environment of the Server being replaced, which the new one is launched in exactly (ADR-0083: the login
    /// shell's, as the desktop app read it, is not read again).
    pub server_env: Vec<(String, String)>,
    pub gui_env: HashMap<String, String>,
    pub caller_spawn: bool,
}

/// `<data_dir>/updates/`.
#[derive(Clone, Debug)]
pub(crate) struct UpdateStore {
    directory: PathBuf,
}

impl UpdateStore {
    /// The store beneath `data_dir`, made private to its user where it is not there yet.
    pub(crate) fn open(data_dir: &Path) -> std::io::Result<Self> {
        let directory = create_dir_beneath(data_dir, UPDATES)?;
        protect_current_user_directory(&directory).map_err(std::io::Error::other)?;
        create_dir_beneath(&directory, STAGED)?;
        Ok(Self { directory })
    }

    /// The store beneath `data_dir` as it stands, made nothing of: for an updater that only looks.
    pub(crate) fn at(data_dir: &Path) -> Self {
        Self {
            directory: data_dir.join(UPDATES),
        }
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    /// `state.json` as it stands, and as nothing was ever stored where it is not there. One that is there and cannot be
    /// read fails: it may hold what the reader chose, which nothing is to be written over until it is read. One read
    /// and not understood is set aside beside it, for there is nothing to wait for.
    pub(crate) fn load(&self) -> std::io::Result<StoredState> {
        let path = self.directory.join(STATE_FILE);
        let bytes = match read_once_let_go(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(StoredState::default());
            }
            Err(error) => {
                return Err(super::apply::in_its_words(
                    &anyhow::Error::from(error).context(format!("read {}", path.display())),
                ));
            }
        };
        Ok(serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            let aside = self.directory.join(UNREADABLE_STATE_FILE);
            tracing::warn!(
                "the updater's state at {} is not understood, and set aside at {}: {error}",
                path.display(),
                aside.display()
            );
            if let Err(error) = std::fs::rename(&path, &aside) {
                tracing::warn!("it could not be set aside: {error}");
            }
            StoredState::default()
        }))
    }

    /// Stores `state`, waiting a moment for whoever reads the one before.
    pub(crate) fn save(&self, state: &StoredState) -> std::io::Result<()> {
        self.save_by(state, replace_private_file)
    }

    /// Stores `state` as [`Self::save`] does, waiting for nobody: for whoever tries again by a clock of its own.
    pub(crate) fn save_at_once(&self, state: &StoredState) -> std::io::Result<()> {
        self.save_by(state, replace_private_file_at_once)
    }

    fn save_by(
        &self,
        state: &StoredState,
        replace: fn(&Path, &[u8]) -> anyhow::Result<()>,
    ) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(state).expect("the updater's state serializes");
        replace(&self.directory.join(STATE_FILE), &bytes)
            .map_err(|error| super::apply::in_its_words(&error))
    }

    /// `staged/<version>/`, emptied of all but the release's notes where `fresh`.
    pub(crate) fn staged_dir(&self, version: Version, fresh: bool) -> std::io::Result<PathBuf> {
        let staged = create_dir_beneath(&self.directory, STAGED)?;
        let directory = create_dir_beneath(&staged, &version.to_string())?;
        if fresh {
            self.clear_staged(version)?;
        }
        Ok(directory)
    }

    /// Where `staged/<version>/` is, made or not.
    pub(crate) fn staged_path(&self, version: Version) -> PathBuf {
        self.directory.join(STAGED).join(version.to_string())
    }

    /// Removes what is staged of `version` but its release notes, which describe it whether or not it stages.
    pub(crate) fn clear_staged(&self, version: Version) -> std::io::Result<()> {
        let directory = self.directory.join(STAGED).join(version.to_string());
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_name() == shaman_release_manifest::RELEASE_NOTES_FILE {
                continue;
            }
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                std::fs::remove_dir_all(&path)?;
            } else {
                std::fs::remove_file(&path)?;
            }
        }
        Ok(())
    }

    /// Where a staged release's notes, once read, are kept.
    pub(crate) fn notes_cache(&self, version: Version) -> PathBuf {
        self.directory
            .join(STAGED)
            .join(version.to_string())
            .join(shaman_release_manifest::RELEASE_NOTES_FILE)
    }

    /// Removes every staged release but those of `keep`, and every partial download, so at most one is ever kept.
    pub(crate) fn sweep(&self, keep: &[Version]) {
        let staged = self.directory.join(STAGED);
        let Ok(entries) = std::fs::read_dir(&staged) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let kept = keep
                .iter()
                .any(|keep| entry.file_name() == keep.to_string().as_str());
            if kept {
                sweep_partial(&path);
                continue;
            }
            let removed = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            if let Err(error) = removed {
                tracing::warn!(
                    "could not remove the staged update at {}: {error}",
                    path.display()
                );
            }
        }
    }

    /// Writes the handoff an apply helper reads, private to its user, and answers its path.
    pub(crate) fn write_handoff(&self, handoff: &ApplyHandoff) -> std::io::Result<PathBuf> {
        let path = self.directory.join(HANDOFF_FILE);
        let bytes = serde_json::to_vec_pretty(handoff).expect("a handoff serializes");
        replace_private_file(&path, &bytes).map_err(|error| super::apply::in_its_words(&error))?;
        Ok(path)
    }
}

/// The file at `path`, waiting a moment where Windows has it held by someone who lets nobody read it meanwhile.
fn read_once_let_go(path: &Path) -> std::io::Result<Vec<u8>> {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
    loop {
        match std::fs::read(path) {
            Err(error)
                if cfg!(windows)
                    && error.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
                    && std::time::Instant::now() < until =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            read => return read,
        }
    }
}

/// Removes the partial downloads left in a staged release's directory.
fn sweep_partial(directory: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if entry.file_name().to_string_lossy().ends_with(".tmp") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> Version {
        text.parse().unwrap()
    }

    #[test]
    fn a_failed_or_snoozed_release_is_let_go_once_moot() {
        let mut state = StoredState {
            failed_version: Some(version("0.6.0")),
            failed_reason: Some("bad".to_owned()),
            snoozed_version: Some(version("0.6.0")),
            ..StoredState::default()
        };
        assert!(!state.clear_moot(version("0.5.0"), Some(version("0.6.0"))));
        assert_eq!(state.failed_version, Some(version("0.6.0")));
        assert!(state.clear_moot(version("0.5.0"), Some(version("0.6.1"))));
        assert_eq!(state.failed_version, None);
        assert_eq!(state.failed_reason, None);
        assert_eq!(state.snoozed_version, None);
        let mut state = StoredState {
            failed_version: Some(version("0.6.0")),
            snoozed_version: Some(version("0.6.0")),
            ..StoredState::default()
        };
        assert!(state.clear_moot(version("0.6.0"), None));
        assert_eq!(state, StoredState::default());
    }

    #[test]
    fn the_state_round_trips_and_an_unreadable_one_reads_as_none() {
        let data = tempfile::tempdir().unwrap();
        let store = UpdateStore::open(data.path()).unwrap();
        assert_eq!(store.load().unwrap(), StoredState::default());
        let state = StoredState {
            last_checked_at: Some(SessionTimestamp(1_796_396_400_000)),
            snoozed_version: Some(version("0.6.0")),
            ..StoredState::default()
        };
        store.save(&state).unwrap();
        assert_eq!(store.load().unwrap(), state);
        std::fs::write(store.directory().join(STATE_FILE), b"{not json").unwrap();
        assert_eq!(store.load().unwrap(), StoredState::default());
    }

    #[test]
    fn a_state_that_cannot_be_read_is_told_from_one_never_stored() {
        let data = tempfile::tempdir().unwrap();
        let store = UpdateStore::open(data.path()).unwrap();
        assert_eq!(store.load().unwrap(), StoredState::default());
        // Read as a file, a folder fails on every platform.
        let path = store.directory().join(STATE_FILE);
        std::fs::create_dir(&path).unwrap();
        let unread = store.load().unwrap_err();
        assert!(unread.to_string().contains(STATE_FILE), "{unread}");
        std::fs::remove_dir(&path).unwrap();

        // Not understood, it is kept beside what is stored next.
        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(store.load().unwrap(), StoredState::default());
        store.save(&StoredState::default()).unwrap();
        assert_eq!(
            std::fs::read(store.directory().join(UNREADABLE_STATE_FILE)).unwrap(),
            b"{not json"
        );
    }

    /// However Windows has it held from being read, it is waited for, and not taken for one never stored.
    #[cfg(windows)]
    #[test]
    fn a_state_held_from_being_read_is_read_once_it_is_let_go() {
        use std::os::windows::fs::OpenOptionsExt as _;

        let data = tempfile::tempdir().unwrap();
        let store = UpdateStore::open(data.path()).unwrap();
        let state = StoredState {
            snoozed_version: Some(version("0.6.0")),
            ..StoredState::default()
        };
        store.save(&state).unwrap();
        let hold = || {
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(store.directory().join(STATE_FILE))
                .unwrap()
        };
        let held = hold();
        let holding = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(60));
            drop(held);
        });
        assert_eq!(store.load().unwrap(), state);
        holding.join().unwrap();
        let held = hold();
        store.load().unwrap_err();
        drop(held);
        assert_eq!(store.load().unwrap(), state);
    }

    #[test]
    fn a_state_begun_without_the_one_before_it_takes_up_all_it_says_nothing_of() {
        let notice = GivenNotice {
            notice: Uuid::nil(),
            claimant: Uuid::nil(),
        };
        let before = StoredState {
            last_checked_at: Some(SessionTimestamp(1)),
            failed_version: Some(version("0.6.0")),
            failed_reason: Some("it did not start".to_owned()),
            given_rollback_notice: Some(notice),
            snoozed_version: Some(version("0.6.0")),
            ..StoredState::default()
        };
        assert_eq!(StoredState::default().over(before.clone()), before);
        let since = StoredState {
            last_checked_at: Some(SessionTimestamp(2)),
            failed_version: Some(version("0.7.0")),
            ..StoredState::default()
        };
        let over = since.over(before);
        assert_eq!(over.last_checked_at, Some(SessionTimestamp(2)));
        assert_eq!(over.failed_version, Some(version("0.7.0")));
        assert_eq!(over.failed_reason, None, "which was of the other's failure");
        assert_eq!(over.snoozed_version, Some(version("0.6.0")));
    }

    #[test]
    fn staging_afresh_keeps_the_release_notes_already_read() {
        let data = tempfile::tempdir().unwrap();
        let store = UpdateStore::open(data.path()).unwrap();
        let directory = store.staged_dir(version("0.6.0"), false).unwrap();
        std::fs::write(store.notes_cache(version("0.6.0")), b"notes").unwrap();
        std::fs::create_dir_all(directory.join("unpacked/stem")).unwrap();
        std::fs::write(directory.join("archive.tar.gz"), b"archive").unwrap();
        store.staged_dir(version("0.6.0"), true).unwrap();
        assert!(store.notes_cache(version("0.6.0")).is_file());
        assert!(!directory.join("unpacked").exists());
        assert!(!directory.join("archive.tar.gz").exists());
    }

    #[test]
    fn a_sweep_keeps_one_staged_release_and_no_partial_download() {
        let data = tempfile::tempdir().unwrap();
        let store = UpdateStore::open(data.path()).unwrap();
        let old = store.staged_dir(version("0.4.0"), true).unwrap();
        let kept = store.staged_dir(version("0.6.0"), true).unwrap();
        std::fs::write(kept.join("archive.tar.gz.tmp"), b"partial").unwrap();
        std::fs::write(kept.join("manifest.json"), b"{}").unwrap();
        store.sweep(&[version("0.6.0")]);
        assert!(!old.exists());
        assert!(kept.join("manifest.json").exists());
        assert!(!kept.join("archive.tar.gz.tmp").exists());
        store.sweep(&[]);
        assert!(!kept.exists());
    }
}
