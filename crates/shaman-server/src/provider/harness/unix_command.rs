//! Finding an executable as Unix would run it: a file with an executable bit, found by its bare
//! name in each directory of a `PATH` in turn. Looks at files alone and launches nothing.

use std::path::{Path, PathBuf};

/// Whether `path` is a file Unix would run: one with an executable bit. A Windows host running
/// Shaman's tests of a Unix machine has no such bit, and takes any file.
pub(crate) fn runnable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

/// The first file named `name` in `directories`, taken in turn, that Unix would run.
pub(crate) fn find_runnable(
    name: &Path,
    directories: impl IntoIterator<Item = PathBuf>,
) -> Option<PathBuf> {
    directories
        .into_iter()
        .map(|directory| directory.join(name))
        .find(|candidate| runnable(candidate))
}
