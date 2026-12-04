//! The apply journal, `<data_dir>/updates/apply-journal.json`, and the lock beside it an apply helper holds for as
//! long as it runs (ADR-0100).
//!
//! The journal is written whole at each phase, so a Client showing the apply reads where it has come to, and removed
//! once the update is committed or rolled back. A journal still there once no helper holds the lock was left by one
//! that never finished — the machine lost power, say — and whatever it names beside the install is swept away by the
//! next Server to start, which is running, so is healthy, whichever version it is.

use std::{
    fs::File,
    path::{Path, PathBuf},
};

use fs2::FileExt;

use super::fs::ApplyFs;
use crate::{
    protocol::update::{APPLY_JOURNAL_FILE, APPLY_LOCK_FILE, ApplyJournal, ApplyPhase},
    runtime::replace_private_file,
};

/// What a backup of the Session database is kept beneath, in a folder per version it was taken of.
pub(crate) const BACKUP_DIR: &str = "backup";

/// The journal of one apply, kept at `path`.
pub(crate) struct Journal {
    path: PathBuf,
    pub(crate) entry: ApplyJournal,
}

impl Journal {
    pub(crate) fn new(updates_dir: &Path, entry: ApplyJournal) -> Self {
        Self {
            path: updates_dir.join(APPLY_JOURNAL_FILE),
            entry,
        }
    }

    /// Moves to `phase`, writing the journal whole; a journal that cannot be written is no reason to stop.
    pub(crate) fn enter(&mut self, phase: ApplyPhase) {
        self.entry.phase = phase;
        tracing::info!("phase: {phase:?}");
        let bytes = serde_json::to_vec_pretty(&self.entry).expect("a journal serializes");
        if let Err(error) = replace_private_file(&self.path, &bytes) {
            tracing::warn!("could not write the apply journal: {error:#}");
        }
    }

    pub(crate) fn remove(&self) {
        if let Err(error) = std::fs::remove_file(&self.path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("could not remove the apply journal: {error}");
        }
    }
}

/// The apply lock, held.
pub(crate) struct ApplyLock(#[allow(dead_code)] File);

/// Takes the apply lock in `updates_dir`, answering `None` where another helper holds it.
pub(crate) fn take_apply_lock(updates_dir: &Path) -> std::io::Result<Option<ApplyLock>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(updates_dir.join(APPLY_LOCK_FILE))?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(Some(ApplyLock(file))),
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Sweeps away what an apply helper that never finished left in `updates_dir` and beside the install, where no helper
/// is running: its journal, what it staged or set aside beside the install, and its copy of the Session database.
/// Answers the journal it found, if any. A helper still running is left to finish.
pub(crate) fn sweep_unfinished(fs: &dyn ApplyFs, updates_dir: &Path) -> Option<ApplyJournal> {
    let path = updates_dir.join(APPLY_JOURNAL_FILE);
    let bytes = std::fs::read(&path).ok();
    let backups = updates_dir.join(BACKUP_DIR);
    if bytes.is_none() && !fs.exists(&backups) {
        return None;
    }
    let _held = match take_apply_lock(updates_dir) {
        Ok(Some(held)) => held,
        // A helper is applying an update now, and is let finish; one whose lock cannot be read is let be.
        Ok(None) | Err(_) => return None,
    };
    let journal = bytes.and_then(|bytes| {
        serde_json::from_slice::<ApplyJournal>(&bytes)
            .inspect_err(|error| tracing::warn!("an unreadable apply journal is swept: {error}"))
            .ok()
    });
    match &journal {
        Some(journal) => tracing::warn!(
            "an update from {} to {} never finished, stopping at {:?}; sweeping what it left",
            journal.from_version,
            journal.target_version,
            journal.phase
        ),
        None => tracing::warn!("sweeping what an update that never finished left"),
    }
    for left in journal.iter().flat_map(|journal| &journal.backup_paths) {
        if let Err(error) = fs.remove(left) {
            tracing::warn!("could not remove {}: {error}", left.display());
        }
    }
    let _ = fs.remove(&backups);
    let _ = std::fs::remove_file(&path);
    journal
}

#[cfg(test)]
mod tests {
    use super::{super::fs::OsFs, *};
    use crate::protocol::{SessionTimestamp, update::InstallKind};

    fn entry(left: Vec<PathBuf>) -> ApplyJournal {
        ApplyJournal {
            from_version: "0.1.0".to_owned(),
            target_version: "0.2.0".to_owned(),
            phase: ApplyPhase::Stopping,
            install_kind: InstallKind::Bare,
            started_at: SessionTimestamp(1),
            backup_paths: left,
            db_backup_path: None,
        }
    }

    #[test]
    fn each_phase_is_written_whole_and_the_journal_removed_at_the_end() {
        let updates = tempfile::tempdir().unwrap();
        let mut journal = Journal::new(updates.path(), entry(Vec::new()));
        journal.enter(ApplyPhase::Replacing);
        let read: ApplyJournal = serde_json::from_slice(
            &std::fs::read(updates.path().join(APPLY_JOURNAL_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(read.phase, ApplyPhase::Replacing);
        journal.remove();
        assert!(!updates.path().join(APPLY_JOURNAL_FILE).exists());
    }

    #[test]
    fn what_an_unfinished_apply_left_is_swept_once_no_helper_runs() {
        let updates = tempfile::tempdir().unwrap();
        let install = tempfile::tempdir().unwrap();
        let staged = install.path().join(".shaman.new.ab");
        let backup = install.path().join(".shaman.prev.ab");
        std::fs::write(&staged, b"new").unwrap();
        std::fs::write(&backup, b"old").unwrap();
        std::fs::create_dir_all(updates.path().join("backup/0.1.0")).unwrap();
        let mut journal = Journal::new(updates.path(), entry(vec![staged.clone(), backup.clone()]));
        journal.enter(ApplyPhase::Replacing);

        let helper = take_apply_lock(updates.path()).unwrap().unwrap();
        assert!(
            sweep_unfinished(&OsFs, updates.path()).is_none(),
            "a helper still running is let finish"
        );
        assert!(staged.exists());
        drop(helper);

        let swept = sweep_unfinished(&OsFs, updates.path()).unwrap();
        assert_eq!(swept.phase, ApplyPhase::Replacing);
        assert!(!staged.exists() && !backup.exists());
        assert!(!updates.path().join("backup").exists());
        assert!(!updates.path().join(APPLY_JOURNAL_FILE).exists());
        assert!(sweep_unfinished(&OsFs, updates.path()).is_none());
    }
}
