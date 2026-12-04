//! What an update on Windows leaves beside an install for a later start to sweep (ADR-0100): a running executable
//! cannot be removed there, only renamed, so the `shaman.exe` an open TUI or a Keeper still runs, and the
//! `shaman-desktop.exe` the app ran, wait as `.shaman.old.<id>` and `.shaman-desktop.old.<id>` — and the icon beside
//! them as `.app-icon-256.old.<id>` — until whichever of `shaman` and `shaman-desktop` starts next finds them let go.
//!
//! No sweep is made while an update is being applied, whose rollback may still need what it set aside.

use std::path::Path;

use fs2::FileExt;

use crate::protocol::update::{APPLY_JOURNAL_FILE, APPLY_LOCK_FILE, ApplyJournal};

/// Sweeps what an update set aside beside this process's own executable — `shaman`'s or `shaman-desktop`'s, each of
/// which does so as it starts — unless an update is being applied under the Channel's data directory `data_dir`. Only
/// Windows leaves anything to sweep, so it does nothing elsewhere.
///
/// First it puts back any installed file an update set aside and left missing — on Windows an executable is renamed
/// aside before its replacement is renamed in, and an update killed between the two leaves nothing at the installed
/// path — so `shaman-desktop`, which no Server starts, can bring `shaman` back. The Server's own start resolves the
/// rest of what such an update left.
pub fn sweep_beside_current_executable(data_dir: &Path) {
    #[cfg(windows)]
    {
        restore_missing_installed(data_dir);
        if let Some(directory) = std::env::current_exe()
            .ok()
            .as_deref()
            .and_then(Path::parent)
        {
            sweep_set_aside(directory, data_dir);
        }
    }
    #[cfg(not(windows))]
    let _ = data_dir;
}

/// Puts back each file an update that never finished set aside where nothing stands at its installed path now, where
/// that update resolves to the version it set aside and no helper is applying one; answers how many it put back.
pub fn restore_missing_installed(data_dir: &Path) -> usize {
    let updates = data_dir.join("updates");
    let Ok(bytes) = std::fs::read(updates.join(APPLY_JOURNAL_FILE)) else {
        return 0;
    };
    let Ok(journal) = serde_json::from_slice::<ApplyJournal>(&bytes) else {
        return 0;
    };
    if !journal.keeps_old_version() {
        return 0;
    }
    let Ok(lock) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(updates.join(APPLY_LOCK_FILE))
    else {
        return 0;
    };
    // Held while putting back, so no helper begins meanwhile; one running now is let finish.
    if lock.try_lock_exclusive().is_err() {
        return 0;
    }
    let mut restored = 0;
    for replacement in &journal.replacements {
        if std::fs::symlink_metadata(&replacement.installed).is_err()
            && std::fs::symlink_metadata(&replacement.set_aside).is_ok()
        {
            match std::fs::rename(&replacement.set_aside, &replacement.installed) {
                Ok(()) => restored += 1,
                Err(error) => tracing::warn!(
                    "could not put back {}: {error}",
                    replacement.installed.display()
                ),
            }
        }
    }
    restored
}

/// Whether `name` is one an update sets aside beside an install on Windows.
pub fn is_set_aside(name: &str) -> bool {
    (name.starts_with(".shaman") || name.starts_with(".app-icon-256")) && name.contains(".old.")
}

/// Removes every file an update set aside in `install_dir` that is no longer in use, leaving each still in use for a
/// later start, unless an update is being applied now under the Channel's data directory `data_dir`. Answers how many
/// it removed.
pub fn sweep_set_aside(install_dir: &Path, data_dir: &Path) -> usize {
    if applying(data_dir) {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(install_dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_set_aside(&name) {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => removed += 1,
            Err(error) => tracing::debug!("{name} is still in use: {error}"),
        }
    }
    removed
}

/// Whether an update's apply helper runs over the updates directory `updates`: it holds the apply lock for as long as
/// it runs, and the system lets go of it as the helper ends, however it ends. There is no looking at a lock without
/// taking it, so this takes it for a moment where it is free: a helper beginning meanwhile waits a second for it, and
/// it is let go at once. Blocking I/O: an async caller runs it on a blocking thread.
pub fn helper_running(updates: &Path) -> bool {
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(updates.join(APPLY_LOCK_FILE))
    {
        Ok(lock) => lock.try_lock_exclusive().is_err(),
        Err(_) => false,
    }
}

/// Whether an update is being applied under `data_dir`: its journal stands, or its helper holds the apply lock.
pub(crate) fn applying(data_dir: &Path) -> bool {
    let updates = data_dir.join("updates");
    updates.join(APPLY_JOURNAL_FILE).exists() || helper_running(&updates)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_an_update_set_aside_is_swept_and_nothing_else() {
        let install = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        for name in [
            ".shaman.old.ab12",
            ".shaman-desktop.old.ab12",
            ".app-icon-256.old.ab12",
            ".shaman.old.ab12.failed",
            "shaman.exe",
            ".shaman.new.ab12",
        ] {
            std::fs::write(install.path().join(name), b"x").unwrap();
        }
        assert_eq!(sweep_set_aside(install.path(), data.path()), 4);
        let mut left: Vec<_> = std::fs::read_dir(install.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, [".shaman.new.ab12", "shaman.exe"]);
    }

    fn journal(data: &Path, phase: &str, installed: &Path, set_aside: &Path) {
        std::fs::create_dir_all(data.join("updates")).unwrap();
        std::fs::write(
            data.join("updates").join(APPLY_JOURNAL_FILE),
            serde_json::to_vec(&serde_json::json!({
                "from_version": "0.1.0",
                "target_version": "0.2.0",
                "phase": phase,
                "install_kind": "desktop",
                "started_at": 1,
                "replacements": [{
                    "installed": installed,
                    "staged": installed.with_file_name(".shaman.exe.new.ab"),
                    "set_aside": set_aside,
                }],
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn an_executable_left_set_aside_with_nothing_in_its_place_is_put_back() {
        let install = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let installed = install.path().join("shaman.exe");
        let set_aside = install.path().join(".shaman.old.ab");
        std::fs::write(&set_aside, b"old").unwrap();
        journal(data.path(), "replacing", &installed, &set_aside);
        std::fs::write(data.path().join("updates").join(APPLY_LOCK_FILE), b"").unwrap();
        assert_eq!(restore_missing_installed(data.path()), 1);
        assert_eq!(std::fs::read(&installed).unwrap(), b"old");
        assert!(!set_aside.exists());
    }

    #[test]
    fn nothing_is_put_back_while_a_helper_runs_or_once_the_new_version_may_have_served() {
        let install = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let installed = install.path().join("shaman.exe");
        let set_aside = install.path().join(".shaman.old.ab");
        std::fs::write(&set_aside, b"old").unwrap();
        journal(data.path(), "starting", &installed, &set_aside);
        let lock =
            std::fs::File::create(data.path().join("updates").join(APPLY_LOCK_FILE)).unwrap();
        assert_eq!(restore_missing_installed(data.path()), 0);
        journal(data.path(), "replacing", &installed, &set_aside);
        lock.lock_exclusive().unwrap();
        assert_eq!(restore_missing_installed(data.path()), 0);
        assert!(!installed.exists());
    }

    #[test]
    fn nothing_is_swept_while_an_update_is_applied() {
        let install = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(install.path().join(".shaman.old.ab12"), b"x").unwrap();
        std::fs::create_dir_all(data.path().join("updates")).unwrap();
        let lock =
            std::fs::File::create(data.path().join("updates").join(APPLY_LOCK_FILE)).unwrap();
        lock.lock_exclusive().unwrap();
        assert_eq!(sweep_set_aside(install.path(), data.path()), 0);
        FileExt::unlock(&lock).unwrap();
        std::fs::write(data.path().join("updates").join(APPLY_JOURNAL_FILE), b"{}").unwrap();
        assert_eq!(sweep_set_aside(install.path(), data.path()), 0);
        std::fs::remove_file(data.path().join("updates").join(APPLY_JOURNAL_FILE)).unwrap();
        assert_eq!(sweep_set_aside(install.path(), data.path()), 1);
    }
}
