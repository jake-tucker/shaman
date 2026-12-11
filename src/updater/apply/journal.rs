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
    disk::{ApplyFs, retrying},
    swap::ApplyFailure,
};
use crate::{
    protocol::update::{
        APPLY_JOURNAL_FILE, APPLY_LOCK_FILE, ApplyJournal, ApplyPhase, JournalReplacement,
        NewServer, RollbackNotice,
    },
    updater::{Platform, UpdateStore, store::HANDOFF_FILE},
};

/// What a backup of the Session database is kept beneath, in a folder per version it was taken of.
pub(crate) const BACKUP_DIR: &str = "backup";

/// The journal of one apply, kept at `path`.
pub(crate) struct Journal {
    path: PathBuf,
    /// Whose ways a file is held by.
    platform: Platform,
    pub(crate) entry: ApplyJournal,
}

impl Journal {
    pub(crate) fn new(updates_dir: &Path, entry: ApplyJournal) -> Self {
        Self {
            path: updates_dir.join(APPLY_JOURNAL_FILE),
            platform: Platform::this(),
            entry,
        }
    }

    /// Moves to `phase`, writing the journal whole on `disk`, tried again for a while where a scan or a reader holds
    /// the one before it on Windows. A journal that cannot be written fails: what the phase
    /// goes on to change would otherwise be left for a later start to resolve by a journal telling of an earlier one,
    /// so its caller gives up before changing anything more where it can.
    pub(crate) fn enter(
        &mut self,
        disk: &dyn ApplyFs,
        phase: ApplyPhase,
    ) -> Result<(), ApplyFailure> {
        self.entry.phase = phase;
        tracing::info!("phase: {phase:?}");
        let bytes = serde_json::to_vec_pretty(&self.entry).expect("a journal serializes");
        retrying(disk, self.platform, || {
            disk.write_private(&self.path, &bytes)
        })
        .map_err(|error| {
            tracing::error!("could not write the apply journal: {error:#}");
            ApplyFailure::from(format!("could not write the update's journal: {error}"))
        })
    }

    pub(crate) fn remove(&self, disk: &dyn ApplyFs) {
        if let Err(error) = disk.remove(&self.path) {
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

/// Which version a recovery leaves installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keep {
    Old,
    New,
}

/// Resolves what the apply `entry` journals left, its helper no longer running or giving up. Which version stays is
/// decided once, for every file and bundle alike, so the install is never left part one version and part the other:
///
/// - **The old version**, where the apply never started the new one, or was rolling back from a new Server it ended
///   unready, holding the election, so that Server served nothing. Only then is the Session database put back — from
///   its copy, or, where there was none to copy, by removing the one the new version made — and first, so a database
///   that cannot be put back leaves the binaries as they are.
/// - **The new version** otherwise: once a new Server was started and may have served, its database is never put back
///   — the copy is kept beside the update's store, as `kept-before-<version>`, and nothing restores it — and an apply
///   that had come as far as committing is finished.
///
/// Which version each path holds is told apart rather than assumed — an app bundle by the build of the `shaman` it
/// carries, a file by whether it is still the very file linked aside — so a kill between any two steps is resolved
/// alike. What is let go and cannot be — an executable Windows still runs — is left under a name the startup sweep
/// of set-aside files knows. A rollback, once all of it is put back, is recorded in `state.json` — the failed version
/// and the Notice its Clients are told once — and only then is the journal let go, so a kill between the two leaves
/// the journal for the next start to record it from. Where any of it cannot be resolved, the journal stays, with every
/// copy, for a later start, and that start opens no storage.
pub(crate) fn recover(
    disk: &dyn ApplyFs,
    updates_dir: &Path,
    data_dir: &Path,
    entry: Option<&ApplyJournal>,
) -> Recovery {
    let backups = updates_dir.join(BACKUP_DIR);
    let journal = updates_dir.join(APPLY_JOURNAL_FILE);
    let Some(entry) = entry else {
        if disk.exists(&backups) && disk.remove(&backups).is_err() {
            return Recovery::Kept(
                "could not remove a stray copy of the session database".to_owned(),
            );
        }
        let _ = disk.remove(&journal);
        return Recovery::Resolved { restored: false };
    };
    let keep = if entry.keeps_old_version() {
        Keep::Old
    } else {
        Keep::New
    };
    let rolling_back = keep == Keep::Old && entry.new_server == NewServer::EndedUnready;
    if rolling_back
        && let Some(copy) = database_to_restore(disk, entry)
        && let Err(failure) = database::restore(disk, data_dir, copy)
    {
        let kept = format!("{failure}; nothing else is put back until it is");
        tracing::error!("what an unfinished update left is kept for a later start: {kept}");
        return Recovery::Kept(kept);
    }
    let mut failures = Vec::new();
    let mut restored = false;
    for replacement in &entry.replacements {
        match settle(disk, replacement, keep, entry.target_identity.as_deref()) {
            Ok(moved) => restored |= moved,
            Err(error) => failures.push(format!(
                "could not settle {}: {error}",
                replacement.installed.display()
            )),
        }
    }
    if !failures.is_empty() {
        let kept = failures.join("; ");
        tracing::error!("what an unfinished update left is kept for a later start: {kept}");
        return Recovery::Kept(kept);
    }
    if keep == Keep::New && disk.exists(&backups) {
        let kept = updates_dir.join(format!("kept-before-{}", entry.target_version));
        let _ = disk.remove(&kept);
        match disk.rename(&backups, &kept) {
            Ok(()) => tracing::warn!(
                "the new version may have served, so its database is kept; the copy taken before the update is \
                 left at {}",
                kept.display()
            ),
            Err(error) => tracing::warn!("could not keep the database's copy aside: {error}"),
        }
    }
    // Recorded before the journal or the database's copy is let go: a record that cannot be written keeps both for a
    // later start, which opens no storage meanwhile, so the journal never outlives a database it no longer describes.
    if rolling_back
        && let Some(notice) = &entry.rollback_notice
        && let Err(error) = retrying(disk, Platform::this(), || {
            record_rollback(&UpdateStore::at(data_dir), entry, notice)
        })
    {
        let kept = format!("could not record the rollback: {error}");
        tracing::error!("what an unfinished update left is kept for a later start: {kept}");
        return Recovery::Kept(kept);
    }
    let _ = disk.remove(&backups);
    let _ = disk.remove(&journal);
    Recovery::Resolved { restored }
}

/// What the Session database is put back from in a rollback: `Some(Some(copy))` from its copy, `Some(None)` where
/// there was no database to copy, so the one the new version made is removed, and `None` where it is left as it is —
/// the apply never looked, or the copy was already put back and let go.
fn database_to_restore<'a>(
    disk: &dyn ApplyFs,
    entry: &'a ApplyJournal,
) -> Option<Option<&'a Path>> {
    match (entry.db_backup_path.as_deref(), entry.db_existed) {
        (Some(copy), _) if disk.exists(copy) => Some(Some(copy)),
        (None, Some(false)) => Some(None),
        _ => None,
    }
}

/// Records in `state.json`, for the old Server to tell its Clients once, that the update `entry` journals failed and
/// was rolled back as `notice` tells. Written while the election is held, so no Server writes it meanwhile. Tried once,
/// for whoever asks to try again ([`retrying`]).
pub(crate) fn record_rollback(
    store: &UpdateStore,
    entry: &ApplyJournal,
    notice: &RollbackNotice,
) -> std::io::Result<()> {
    let mut stored = store.load()?;
    stored.failed_version = entry.target_version.parse().ok();
    stored.failed_reason = Some(notice.reason.clone());
    stored.staged = None;
    stored.pending_rollback_notice = Some(notice.clone());
    store.save_at_once(&stored)
}

/// Where a version set aside meanwhile is put, beside what it was set aside from: a name the startup sweep of set-aside
/// files knows on Windows.
fn failed_beside(replacement: &JournalReplacement) -> PathBuf {
    PathBuf::from(format!("{}.failed", replacement.set_aside.display()))
}

/// Leaves `replacement` holding the version `keep` at its installed path, and nothing beside it, answering whether
/// that version had to be put back there.
fn settle(
    disk: &dyn ApplyFs,
    replacement: &JournalReplacement,
    keep: Keep,
    target_identity: Option<&str>,
) -> std::io::Result<bool> {
    let installed = &replacement.installed;
    let failed = failed_beside(replacement);
    let candidates = [
        installed.clone(),
        replacement.staged.clone(),
        replacement.set_aside.clone(),
        failed.clone(),
    ];
    // Which candidate holds the version kept, and which hold the other.
    let holds: Vec<Option<Keep>> = if is_bundle(disk, &candidates) {
        let identity = target_identity.ok_or_else(|| {
            std::io::Error::other("the journal names no build to tell the bundles apart by")
        })?;
        candidates
            .iter()
            .map(|path| {
                disk.exists(path).then(|| {
                    match crate::build_identity::for_executable(
                        path.join("Contents/Helpers/shaman"),
                    ) {
                        Ok(found) if found == identity => Keep::New,
                        _ => Keep::Old,
                    }
                })
            })
            .collect()
    } else {
        file_versions(disk, replacement, keep)
    };
    let kept_at = candidates
        .iter()
        .zip(&holds)
        .position(|(_, holds)| *holds == Some(keep));
    let moved = match kept_at {
        Some(0) => false,
        Some(index) => {
            let from = &candidates[index];
            if disk.exists(installed) {
                let aside = if *from == failed {
                    PathBuf::from(format!("{}.2", failed.display()))
                } else {
                    failed.clone()
                };
                let _ = disk.remove(&aside);
                disk.rename(installed, &aside)?;
                if let Err(error) = disk.rename(from, installed) {
                    let _ = disk.rename(&aside, installed);
                    return Err(error);
                }
                let_go(disk, &aside);
            } else {
                disk.rename(from, installed)?;
            }
            true
        }
        // Nothing at the installed path and no copy of the version kept: the other version is put there rather than
        // leave nothing installed.
        None if !disk.exists(installed) => {
            let other = candidates
                .iter()
                .zip(&holds)
                .find(|(_, holds)| holds.is_some())
                .map(|(path, _)| path.clone())
                .ok_or_else(|| std::io::Error::other("no copy of either version is left"))?;
            tracing::error!(
                "no copy of the version kept is left for {}, so the other is put back there",
                installed.display()
            );
            disk.rename(&other, installed)?;
            true
        }
        // What is installed is the version kept, though nothing beside it could say so.
        None => false,
    };
    for path in &candidates[1..] {
        if disk.exists(path) {
            let_go(disk, path);
        }
    }
    Ok(moved)
}

/// Whether the candidates of a replacement are app bundles rather than files.
fn is_bundle(disk: &dyn ApplyFs, candidates: &[PathBuf]) -> bool {
    candidates
        .iter()
        .any(|path| disk.exists(&path.join("Contents")))
}

/// Which version each candidate of a file's replacement holds — installed, staged, set aside, failed — by the steps
/// that put them there: what is staged is the new version and what is set aside the old, either way; what is installed
/// is the old while it is the very file linked aside, or while nothing was set aside and the old is kept, and the new
/// otherwise; and what a rollback set aside as failed is the new.
fn file_versions(
    disk: &dyn ApplyFs,
    replacement: &JournalReplacement,
    keep: Keep,
) -> Vec<Option<Keep>> {
    let set_aside = disk.exists(&replacement.set_aside);
    let installed = disk.exists(&replacement.installed).then(|| {
        if set_aside {
            if disk.same_file(&replacement.installed, &replacement.set_aside) {
                Keep::Old
            } else {
                Keep::New
            }
        } else {
            // Nothing set aside: either the swap never set it aside, or it was let go once committed.
            keep
        }
    });
    vec![
        installed,
        disk.exists(&replacement.staged).then_some(Keep::New),
        set_aside.then_some(Keep::Old),
        disk.exists(&failed_beside(replacement))
            .then_some(Keep::New),
    ]
}

/// Removes `path`, or, where Windows still runs it, leaves it for the startup sweep of set-aside files.
fn let_go(disk: &dyn ApplyFs, path: &Path) {
    if let Err(error) = disk.remove(path) {
        tracing::info!(
            "left {} for a later start to remove: {error}",
            path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::disk::{
            OsFs, RETRY_FOR,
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
        write_journal(left, phase, db_backup_path, |_| {});
    }

    /// Journals `phase` as [`journal`] does, the entry first changed by `change`.
    fn write_journal(
        left: &Left,
        phase: ApplyPhase,
        db_backup_path: Option<PathBuf>,
        change: impl FnOnce(&mut ApplyJournal),
    ) {
        let new_server = match phase {
            ApplyPhase::RollingBack => NewServer::EndedUnready,
            ApplyPhase::Starting | ApplyPhase::Committing | ApplyPhase::Relaunching => {
                NewServer::Started
            }
            _ => NewServer::NotStarted,
        };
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
                target_identity: None,
                new_server,
                db_existed: None,
                rollback_notice: None,
            },
        );
        change(&mut journal.entry);
        journal.enter(&OsFs, phase).unwrap();
    }

    fn notice() -> RollbackNotice {
        RollbackNotice {
            id: uuid::Uuid::new_v4(),
            attempted_version: "0.2.0".to_owned(),
            restored_version: "0.1.0".to_owned(),
            reason: "the new version was not ready".to_owned(),
            log_path: PathBuf::from("update.log"),
        }
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    /// The journal `left` holds, as a helper on Windows goes on writing it.
    fn on_windows(left: &Left) -> Journal {
        journal(left, ApplyPhase::Preparing, None);
        let path = left.updates.join(APPLY_JOURNAL_FILE);
        let mut journal = Journal::new(
            &left.updates,
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap(),
        );
        journal.platform = Platform::Windows;
        journal
    }

    fn phase(left: &Left) -> ApplyPhase {
        let written = std::fs::read(left.updates.join(APPLY_JOURNAL_FILE)).unwrap();
        serde_json::from_slice::<ApplyJournal>(&written)
            .unwrap()
            .phase
    }

    #[test]
    fn a_journal_held_for_a_moment_is_written_once_it_is_let_go_and_one_held_for_good_fails() {
        let held = || std::io::Error::from_raw_os_error(32);
        let left = left();
        let mut journal = on_windows(&left);
        let disk = FaultyFs::new().failing(Fault::on(Op::WriteFile, held).times(3));
        journal.enter(&disk, ApplyPhase::Stopping).unwrap();
        assert_eq!(disk.pauses.lock().unwrap().len(), 3);
        assert_eq!(phase(&left), ApplyPhase::Stopping);

        let disk = FaultyFs::new().failing(Fault::on(Op::WriteFile, held).always());
        journal.enter(&disk, ApplyPhase::Replacing).unwrap_err();
        assert_eq!(*disk.elapsed.lock().unwrap(), RETRY_FOR);

        // However long each write takes to fail, no more than one is under way once the time is up.
        let slow = Duration::from_millis(500);
        let disk = FaultyFs::new().failing(Fault::on(Op::WriteFile, held).always().taking(slow));
        journal.enter(&disk, ApplyPhase::Replacing).unwrap_err();
        let elapsed = *disk.elapsed.lock().unwrap();
        assert!(elapsed <= RETRY_FOR + slow, "{elapsed:?}");

        // A disk that is full is not one that holds it.
        let full = || std::io::Error::from(std::io::ErrorKind::StorageFull);
        let disk = FaultyFs::new().failing(Fault::on(Op::WriteFile, full));
        journal.enter(&disk, ApplyPhase::Replacing).unwrap_err();
        assert!(disk.pauses.lock().unwrap().is_empty());
        assert_eq!(phase(&left), ApplyPhase::Stopping);
    }

    /// As a scan of the file just written holds it: open, and letting nobody replace it meanwhile.
    #[cfg(windows)]
    #[test]
    fn a_journal_another_process_holds_open_is_replaced_once_it_is_closed() {
        use std::os::windows::fs::OpenOptionsExt as _;

        let left = left();
        let mut journal = on_windows(&left);
        let scan = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(left.updates.join(APPLY_JOURNAL_FILE))
            .unwrap();
        let closing = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let closes = closing.clone();
        let scanning = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            closes.store(true, std::sync::atomic::Ordering::SeqCst);
            drop(scan);
        });
        journal.enter(&OsFs, ApplyPhase::Stopping).unwrap();
        assert!(
            closing.load(std::sync::atomic::Ordering::SeqCst),
            "not while it was held"
        );
        scanning.join().unwrap();
        assert_eq!(phase(&left), ApplyPhase::Stopping);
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

    #[test]
    fn a_rollback_is_recorded_before_its_journal_is_let_go_wherever_it_is_killed() {
        let notice = notice();
        for change in 0.. {
            let left = left();
            std::fs::write(&left.installed, "new").unwrap();
            std::fs::write(&left.replacement.set_aside, "old").unwrap();
            write_journal(&left, ApplyPhase::RollingBack, None, |entry| {
                entry.rollback_notice = Some(notice.clone());
            });
            let disk = FaultyFs::new().crashing_at(change);
            let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                sweep_unfinished(&disk, &left.updates, &left.data)
            }))
            .is_err();
            let store = UpdateStore::at(&left.data);
            if !left.updates.join(APPLY_JOURNAL_FILE).exists() {
                let stored = store.load().unwrap();
                assert_eq!(
                    stored.pending_rollback_notice.as_ref(),
                    Some(&notice),
                    "killed at {change}: the journal is gone and the rollback not recorded"
                );
                assert_eq!(stored.failed_version, Some("0.2.0".parse().unwrap()));
            }
            // The next start finishes whatever was left, the rollback recorded either way.
            assert!(matches!(
                sweep_unfinished(&OsFs, &left.updates, &left.data),
                Recovery::Resolved { .. } | Recovery::Nothing
            ));
            assert_eq!(read(&left.installed), "old", "killed at {change}");
            assert_eq!(
                store.load().unwrap().pending_rollback_notice,
                Some(notice.clone())
            );
            assert!(!left.updates.join(APPLY_JOURNAL_FILE).exists());
            if !killed {
                assert!(change > 0, "never killed");
                break;
            }
        }
    }

    #[test]
    fn a_rollback_where_there_was_no_database_removes_the_one_the_new_version_made() {
        let left = left();
        std::fs::write(&left.installed, "old").unwrap();
        for made in ["shaman.db", "shaman.db-wal", "shaman.db-shm"] {
            std::fs::write(left.data.join(made), "the new version's").unwrap();
        }
        write_journal(&left, ApplyPhase::RollingBack, None, |entry| {
            entry.db_existed = Some(false);
        });
        assert_eq!(
            sweep_unfinished(&OsFs, &left.updates, &left.data),
            Recovery::Resolved { restored: false }
        );
        for made in ["shaman.db", "shaman.db-wal", "shaman.db-shm"] {
            assert!(!left.data.join(made).exists(), "{made} is left");
        }
    }

    #[test]
    fn a_database_the_apply_never_looked_at_or_that_a_served_version_kept_is_left_as_it_is() {
        for (phase, db_existed) in [
            (ApplyPhase::RollingBack, None),
            (ApplyPhase::Starting, Some(false)),
        ] {
            let left = left();
            std::fs::write(&left.installed, "old").unwrap();
            std::fs::write(left.data.join("shaman.db"), "kept").unwrap();
            write_journal(&left, phase, None, |entry| entry.db_existed = db_existed);
            assert!(matches!(
                sweep_unfinished(&OsFs, &left.updates, &left.data),
                Recovery::Resolved { .. }
            ));
            assert_eq!(read(&left.data.join("shaman.db")), "kept", "{phase:?}");
        }
    }

    #[test]
    fn a_rollback_that_cannot_be_recorded_keeps_its_journal_and_copy_until_it_is() {
        let left = left();
        let notice = notice();
        std::fs::write(&left.installed, "new").unwrap();
        std::fs::write(&left.replacement.set_aside, "old").unwrap();
        std::fs::create_dir_all(left.updates.join("backup/0.1.0")).unwrap();
        let copy = left.updates.join("backup/0.1.0/shaman.db");
        std::fs::write(&copy, "before").unwrap();
        std::fs::write(left.data.join("shaman.db"), "migrated").unwrap();
        write_journal(&left, ApplyPhase::RollingBack, Some(copy), |entry| {
            entry.db_existed = Some(true);
            entry.rollback_notice = Some(notice.clone());
        });
        // A folder where `state.json` goes, so it cannot be written.
        let state = left.updates.join("state.json");
        std::fs::create_dir_all(&state).unwrap();
        assert!(matches!(
            sweep_unfinished(&OsFs, &left.updates, &left.data),
            Recovery::Kept(_)
        ));
        assert!(
            left.updates.join(APPLY_JOURNAL_FILE).exists(),
            "the rollback is left to record"
        );
        assert!(left.updates.join("backup/0.1.0/shaman.db").exists());
        assert_eq!(read(&left.installed), "old");
        assert_eq!(read(&left.data.join("shaman.db")), "before");

        std::fs::remove_dir(&state).unwrap();
        assert_eq!(
            sweep_unfinished(&OsFs, &left.updates, &left.data),
            Recovery::Resolved { restored: false }
        );
        let stored = UpdateStore::at(&left.data).load().unwrap();
        assert_eq!(stored.pending_rollback_notice, Some(notice));
        assert!(!left.updates.join(APPLY_JOURNAL_FILE).exists());
        assert!(!left.updates.join("backup").exists());
        assert_eq!(read(&left.data.join("shaman.db")), "before");
    }
}
