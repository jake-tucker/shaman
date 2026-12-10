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
    runtime::{protect_current_user_directory, replace_private_file},
};

/// The directory beneath a Channel's data directory the updater keeps all it keeps in.
const UPDATES: &str = "updates";
const STATE_FILE: &str = "state.json";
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

    /// `state.json` as it stands, or as nothing was ever stored where it cannot be read.
    pub(crate) fn load(&self) -> StoredState {
        let path = self.directory.join(STATE_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(
                    "the updater's state at {} is unreadable and set aside: {error}",
                    path.display()
                );
                StoredState::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => StoredState::default(),
            Err(error) => {
                tracing::warn!(
                    "the updater's state at {} could not be read: {error}",
                    path.display()
                );
                StoredState::default()
            }
        }
    }

    pub(crate) fn save(&self, state: &StoredState) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(state).expect("the updater's state serializes");
        replace_private_file(&self.directory.join(STATE_FILE), &bytes)
            .map_err(|error| super::apply::as_the_os_said(&error))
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
        replace_private_file(&path, &bytes).map_err(std::io::Error::other)?;
        Ok(path)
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
        assert_eq!(store.load(), StoredState::default());
        let state = StoredState {
            last_checked_at: Some(SessionTimestamp(1_796_396_400_000)),
            snoozed_version: Some(version("0.6.0")),
            ..StoredState::default()
        };
        store.save(&state).unwrap();
        assert_eq!(store.load(), state);
        std::fs::write(store.directory().join(STATE_FILE), b"{not json").unwrap();
        assert_eq!(store.load(), StoredState::default());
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
