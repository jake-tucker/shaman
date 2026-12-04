//! The apply journal, `<data_dir>/updates/apply-journal.json`, and the lock beside it an apply helper holds for as
//! long as it runs (ADR-0100).
//!
//! The journal is written whole at each phase — the first before anything is staged beside the install — so a Client
//! showing the apply reads where it has come to, and removed once the update is committed or rolled back. A journal
//! still there once no helper holds the lock was left by one that never finished — the machine lost power, say — and
//! the next Server to start, before it opens its storage, resolves what it left with [`recover`]: never by removing
//! what was set aside while the install lacks it.

use std::{
    fs::File,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use fs2::FileExt;

use super::{
    database,
    disk::{ApplyFs, sibling},
};
use crate::{
    protocol::update::{
        APPLY_JOURNAL_FILE, APPLY_LOCK_FILE, ApplyJournal, ApplyPhase, JournalReplacement,
    },
    runtime::replace_private_file,
    updater::store::HANDOFF_FILE,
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

/// Takes the apply lock in `updates_dir`, trying again for as long as `patience` while another holds it, answering
/// `None` where one still does. Whoever only looks whether a helper is running takes the lock for a moment to tell,
/// so a helper finding it held tries again before it gives up.
pub(crate) fn take_apply_lock(
    updates_dir: &Path,
    patience: Duration,
) -> std::io::Result<Option<ApplyLock>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(updates_dir.join(APPLY_LOCK_FILE))?;
    let deadline = Instant::now() + patience;
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => return Ok(Some(ApplyLock(file))),
            Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                if Instant::now() >= deadline {
                    return Ok(None);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(error),
        }
    }
}

/// What resolving a helper that never finished came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Recovery {
    /// It left nothing, or a helper is still running.
    Nothing,
    /// What it left is resolved, and the install is whole as it stood before the swap or after it; `restored` says
    /// whether any installed file or bundle was put back from where the helper set it aside.
    Resolved { restored: bool },
    /// What it left could not all be resolved: the journal and every copy are kept for a later start to try again.
    Kept(String),
}

/// Resolves what an apply that never finished left, where no helper runs now, as a Server does as it starts, before
/// it opens its storage: see [`recover`]. Also removes a handoff no helper is left to read, which holds the whole
/// environment of the Server that wrote it.
pub(crate) fn sweep_unfinished(
    disk: &dyn ApplyFs,
    updates_dir: &Path,
    data_dir: &Path,
) -> Recovery {
    let journal = updates_dir.join(APPLY_JOURNAL_FILE);
    let handoff = updates_dir.join(HANDOFF_FILE);
    if !disk.exists(&journal)
        && !disk.exists(&updates_dir.join(BACKUP_DIR))
        && !disk.exists(&handoff)
    {
        return Recovery::Nothing;
    }
    let _held = match take_apply_lock(updates_dir, Duration::ZERO) {
        Ok(Some(held)) => held,
        // A helper is applying an update now, and is let finish; one whose lock cannot be read is let be.
        Ok(None) | Err(_) => return Recovery::Nothing,
    };
    let _ = disk.remove(&handoff);
    let entry = std::fs::read(&journal).ok().and_then(|bytes| {
        serde_json::from_slice::<ApplyJournal>(&bytes)
            .inspect_err(|error| tracing::warn!("an unreadable apply journal is swept: {error}"))
            .ok()
    });
    if let Some(entry) = &entry {
        tracing::warn!(
            "an update from {} to {} never finished, stopping at {:?}; resolving what it left",
            entry.from_version,
            entry.target_version,
            entry.phase
        );
    }
    recover(disk, updates_dir, data_dir, entry.as_ref())
}

/// Resolves what the apply `entry` journals left, its helper no longer running or giving up:
///
/// - Every file or bundle the install lacks is put back from where it was set aside, whatever the phase: what was set
///   aside is never removed while it is the only copy.
/// - An apply that never came as far as starting the new version, or that was rolling back, is undone: whatever it
///   set aside is put back, and — rolling back — the Session database is put back from its copy.
/// - One that had started the new version is kept: what it set aside is let go.
///
/// Whatever was staged beside the install is removed. Only once all of it is resolved are the journal and the
/// database's copy let go; otherwise both stay, with every set-aside copy, for a later start.
pub(crate) fn recover(
    disk: &dyn ApplyFs,
    updates_dir: &Path,
    data_dir: &Path,
    entry: Option<&ApplyJournal>,
) -> Recovery {
    let backups = updates_dir.join(BACKUP_DIR);
    let Some(entry) = entry else {
        if disk.exists(&backups) && disk.remove(&backups).is_err() {
            return Recovery::Kept(
                "could not remove a stray copy of the session database".to_owned(),
            );
        }
        let _ = std::fs::remove_file(updates_dir.join(APPLY_JOURNAL_FILE));
        return Recovery::Resolved { restored: false };
    };
    let committed = matches!(entry.phase, ApplyPhase::Starting | ApplyPhase::Relaunching);
    let mut failures = Vec::new();
    let mut restored = false;
    for replacement in &entry.replacements {
        let lacking = !disk.exists(&replacement.installed);
        let outcome = if disk.exists(&replacement.set_aside) && (lacking || !committed) {
            restored = true;
            put_back(disk, replacement)
        } else if disk.exists(&replacement.set_aside) {
            disk.remove(&replacement.set_aside)
        } else {
            Ok(())
        };
        if let Err(error) = outcome {
            failures.push(format!(
                "could not put back {}: {error}",
                replacement.installed.display()
            ));
        }
        let _ = disk.remove(&replacement.staged);
    }
    if entry.phase == ApplyPhase::RollingBack
        && let Some(copy) = entry.db_backup_path.as_deref()
        && disk.exists(copy)
        && let Err(failure) = database::restore(disk, data_dir, Some(copy))
    {
        failures.push(failure.0);
    }
    if !failures.is_empty() {
        let kept = failures.join("; ");
        tracing::error!("what an unfinished update left is kept for a later start: {kept}");
        return Recovery::Kept(kept);
    }
    let _ = disk.remove(&backups);
    let _ = std::fs::remove_file(updates_dir.join(APPLY_JOURNAL_FILE));
    Recovery::Resolved { restored }
}

/// Puts what `replacement` set aside back where it was installed, setting aside what stands there meanwhile so it is
/// back in place should putting it back fail.
fn put_back(disk: &dyn ApplyFs, replacement: &JournalReplacement) -> std::io::Result<()> {
    if !disk.exists(&replacement.installed) {
        return disk.rename(&replacement.set_aside, &replacement.installed);
    }
    let failed = sibling(&replacement.installed, "failed", "sweep");
    let _ = disk.remove(&failed);
    disk.rename(&replacement.installed, &failed)?;
    if let Err(error) = disk.rename(&replacement.set_aside, &replacement.installed) {
        let _ = disk.rename(&failed, &replacement.installed);
        return Err(error);
    }
    // Windows may still hold what failed, for a later start's sweep of what an update set aside.
    let _ = disk.remove(&failed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        super::disk::{
            OsFs,
            faults::{Fault, FaultyFs, Op},
        },
        *,
    };
    use crate::protocol::{SessionTimestamp, update::InstallKind};

    struct Left {
        _directory: tempfile::TempDir,
        updates: PathBuf,
        data: PathBuf,
        installed: PathBuf,
        replacement: JournalReplacement,
    }

    fn left() -> Left {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let updates = data.join("updates");
        let install = directory.path().join("install");
        std::fs::create_dir_all(&updates).unwrap();
        std::fs::create_dir_all(&install).unwrap();
        let installed = install.join("shaman");
        let replacement = JournalReplacement {
            installed: installed.clone(),
            staged: install.join(".shaman.new.ab"),
            set_aside: install.join(".shaman.old.ab"),
        };
        Left {
            _directory: directory,
            updates,
            data,
            installed,
            replacement,
        }
    }

    fn journal(left: &Left, phase: ApplyPhase, db_backup_path: Option<PathBuf>) {
        let mut journal = Journal::new(
            &left.updates,
            ApplyJournal {
                from_version: "0.1.0".to_owned(),
                target_version: "0.2.0".to_owned(),
                phase,
                install_kind: InstallKind::Bare,
                started_at: SessionTimestamp(1),
                replacements: vec![left.replacement.clone()],
                db_backup_path,
            },
        );
        journal.enter(phase);
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn each_phase_is_written_whole() {
        let left = left();
        journal(&left, ApplyPhase::Replacing, None);
        let read: ApplyJournal =
            serde_json::from_slice(&std::fs::read(left.updates.join(APPLY_JOURNAL_FILE)).unwrap())
                .unwrap();
        assert_eq!(read.phase, ApplyPhase::Replacing);
        assert_eq!(read.replacements, std::slice::from_ref(&left.replacement));
    }

    #[test]
    fn a_running_helper_is_let_finish_and_one_gone_has_what_it_staged_swept() {
        let left = left();
        std::fs::write(&left.installed, "old").unwrap();
        std::fs::write(&left.replacement.staged, "new").unwrap();
        std::fs::write(left.updates.join(HANDOFF_FILE), "{}").unwrap();
        journal(&left, ApplyPhase::Preparing, None);
        let helper = take_apply_lock(&left.updates, Duration::ZERO)
            .unwrap()
            .unwrap();
        assert_eq!(
            sweep_unfinished(&OsFs, &left.updates, &left.data),
            Recovery::Nothing
        );
        assert!(left.replacement.staged.exists());
        drop(helper);
        assert_eq!(
            sweep_unfinished(&OsFs, &left.updates, &left.data),
            Recovery::Resolved { restored: false }
        );
        assert!(
            !left.replacement.staged.exists(),
            "what was staged before anything stopped is swept"
        );
        assert!(
            !left.updates.join(HANDOFF_FILE).exists(),
            "the handoff no helper reads is removed"
        );
        assert!(!left.updates.join(APPLY_JOURNAL_FILE).exists());
        assert_eq!(read(&left.installed), "old");
    }

    #[test]
    fn an_executable_renamed_aside_with_nothing_in_its_place_is_put_back_never_removed() {
        for phase in [ApplyPhase::Replacing, ApplyPhase::Starting] {
            let left = left();
            std::fs::write(&left.replacement.set_aside, "old").unwrap();
            journal(&left, phase, None);
            assert_eq!(
                sweep_unfinished(&OsFs, &left.updates, &left.data),
                Recovery::Resolved { restored: true }
            );
            assert_eq!(read(&left.installed), "old", "{phase:?}");
            assert!(!left.replacement.set_aside.exists());
        }
    }

    #[test]
    fn a_swap_never_started_on_its_new_version_is_undone_and_one_that_was_is_kept() {
        let undone = left();
        std::fs::write(&undone.installed, "new").unwrap();
        std::fs::write(&undone.replacement.set_aside, "old").unwrap();
        journal(&undone, ApplyPhase::Replacing, None);
        assert_eq!(
            sweep_unfinished(&OsFs, &undone.updates, &undone.data),
            Recovery::Resolved { restored: true }
        );
        assert_eq!(read(&undone.installed), "old");

        let kept = left();
        std::fs::write(&kept.installed, "new").unwrap();
        std::fs::write(&kept.replacement.set_aside, "old").unwrap();
        journal(&kept, ApplyPhase::Starting, None);
        assert_eq!(
            sweep_unfinished(&OsFs, &kept.updates, &kept.data),
            Recovery::Resolved { restored: false }
        );
        assert_eq!(read(&kept.installed), "new");
        assert!(!kept.replacement.set_aside.exists());
    }

    #[test]
    fn what_cannot_be_put_back_is_kept_with_its_journal_for_a_later_start() {
        let left = left();
        std::fs::write(&left.replacement.set_aside, "old").unwrap();
        std::fs::create_dir_all(left.updates.join("backup/0.1.0")).unwrap();
        journal(&left, ApplyPhase::RollingBack, None);
        let disk = FaultyFs::new().failing(
            Fault::on(Op::Rename, || {
                std::io::Error::from(std::io::ErrorKind::PermissionDenied)
            })
            .always(),
        );
        assert!(matches!(
            sweep_unfinished(&disk, &left.updates, &left.data),
            Recovery::Kept(_)
        ));
        assert_eq!(read(&left.replacement.set_aside), "old");
        assert!(left.updates.join(APPLY_JOURNAL_FILE).exists());
        assert!(left.updates.join("backup/0.1.0").exists());
        assert_eq!(
            sweep_unfinished(&OsFs, &left.updates, &left.data),
            Recovery::Resolved { restored: true },
            "a later start finishes it"
        );
        assert_eq!(read(&left.installed), "old");
    }

    #[test]
    fn a_rollback_left_half_done_puts_the_database_back_too() {
        let left = left();
        std::fs::create_dir_all(left.updates.join("backup/0.1.0")).unwrap();
        let copy = left.updates.join("backup/0.1.0/shaman.db");
        std::fs::write(&copy, "before").unwrap();
        std::fs::write(&left.installed, "old").unwrap();
        std::fs::write(left.data.join("shaman.db"), "migrated").unwrap();
        std::fs::write(left.data.join("shaman.db-wal"), "new").unwrap();
        journal(&left, ApplyPhase::RollingBack, Some(copy));
        assert_eq!(
            sweep_unfinished(&OsFs, &left.updates, &left.data),
            Recovery::Resolved { restored: false }
        );
        assert_eq!(read(&left.data.join("shaman.db")), "before");
        assert!(!left.data.join("shaman.db-wal").exists());
        assert!(!left.updates.join("backup").exists());
    }
}
