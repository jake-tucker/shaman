//! Cached relocatable Git repository templates shared across integration tests.
//!
//! Spawning a dozen `git init`/`config`/`add`/`commit`/`clone` subprocesses to set up the exact
//! same starting repository in every test costs 1-2 seconds per test on macOS and Windows. When a
//! fixture's repositories hold only symbolic URLs (rewritten at runtime via each test's own
//! `GIT_CONFIG_GLOBAL` `url.<path>.insteadOf`), the template directories contain no absolute paths
//! and can be built once under `CARGO_TARGET_TMPDIR` and copied into each test's tempdir in ~2ms.

use std::path::{Path, PathBuf};

/// Copies a directory tree recursively from `src` to `dst`.
pub fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst)
        .unwrap_or_else(|e| panic!("create directory {}: {e}", dst.display()));
    for entry in
        std::fs::read_dir(src).unwrap_or_else(|e| panic!("read directory {}: {e}", src.display()))
    {
        let entry = entry.expect("read directory entry");
        let file_type = entry.file_type().expect("read entry file type");
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&from, &to);
        } else if file_type.is_file() {
            std::fs::copy(&from, &to)
                .unwrap_or_else(|e| panic!("copy {} to {}: {e}", from.display(), to.display()));
        } else if file_type.is_symlink() {
            let target = std::fs::read_link(&from).expect("read symlink target");
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &to).expect("recreate symlink");
            #[cfg(windows)]
            {
                if from.is_dir() {
                    std::os::windows::fs::symlink_dir(&target, &to).expect("recreate dir symlink");
                } else {
                    std::os::windows::fs::symlink_file(&target, &to)
                        .expect("recreate file symlink");
                }
            }
        }
    }
}

/// Ensures the named template directory exists under `CARGO_TARGET_TMPDIR/git-fixtures/<name>`
/// (building it once under an exclusive lock if absent), then copies its contents into `dest`.
pub fn materialize_cached(name: &str, dest: &Path, build: impl FnOnce(&Path)) {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("git-fixtures");
    std::fs::create_dir_all(&base).expect("create git-fixtures cache directory");
    let template = base.join(name);
    let ready = base.join(format!("{name}.ready"));
    if !ready.is_file() {
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(base.join(format!("{name}.lock")))
            .expect("open git-fixture lock");
        fs2::FileExt::lock_exclusive(&lock).expect("lock git-fixture");
        if !ready.is_file() {
            let staging = base.join(format!(".{name}.staging.{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&staging);
            let _ = std::fs::remove_dir_all(&template);
            std::fs::create_dir_all(&staging).expect("create git-fixture staging dir");
            build(&staging);
            std::fs::rename(&staging, &template).expect("publish git-fixture template");
            std::fs::write(&ready, b"ok").expect("mark git-fixture template ready");
        }
        let _ = fs2::FileExt::unlock(&lock);
    }
    copy_dir_recursive(&template, dest);
}

/// Returns a canonicalized temporary path for building a template without locking conflicts.
pub fn canonical_dir(path: &Path) -> PathBuf {
    shaman::paths::canonical(path).expect("canonicalize directory")
}
