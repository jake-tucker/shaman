//! Which folders hold what does not last on a machine: those a reboot empties, and those the system cleans of what
//! has sat there. Weighed in two places, which share the list of such folders and how a path is told to be in one:
//! `shaman server install`, which warns where the path it would register for a Keeper may be gone after an upgrade or
//! a reboot, and the desktop app, which starts no Server from a path that does not last (ADR-0083). Each adds its
//! own: the user's temporary directory as the OS names it, and what else that caller weighs a path by.

use std::path::{Component, Path};

/// The folders whose contents do not last on the Unixes Shaman runs on, wherever the user's own temporary directory
/// is, which each caller adds from the OS. `/tmp` and `/dev/shm` are emptied at a reboot. `/var/tmp` survives one but
/// is cleaned of what has sat unused for long (systemd's `tmpfiles.d` keeps it 30 days), and `/tmp` is still a place
/// an archive is unpacked to on a Mac, whose own users' temporary directories and caches, App Translocation's among
/// them, are under `/var/folders`. `/private` is where a Mac's `/tmp`, `/var/tmp` and `/var/folders` resolve to. None
/// of these is a path on Windows, where a folder is named under a drive, so they hold nothing there.
pub const TEMPORARY_DIRECTORIES: [&str; 7] = [
    "/tmp",
    "/private/tmp",
    "/var/tmp",
    "/private/var/tmp",
    "/var/folders",
    "/private/var/folders",
    "/dev/shm",
];

/// Whether `path` is in the temporary `folder`, or is it: a component at a time, so `/tmpfiles` is not in `/tmp`, and
/// never where `folder` is a root, `/` or `C:\`, or no path at all, which stands for a temporary directory the OS
/// could not name and would otherwise take every path for temporary. Names are compared whatever their case where
/// `ignore_case`, as [`names_ignore_case`] says this machine's disks compare them.
pub fn within_temporary(path: &Path, folder: &Path, ignore_case: bool) -> bool {
    if !folder
        .components()
        .any(|component| matches!(component, Component::Normal(_)))
    {
        return false;
    }
    let name = |component: Component| {
        let name = component.as_os_str();
        match name.to_str() {
            Some(name) if ignore_case => name.to_lowercase().into(),
            _ => name.to_owned(),
        }
    };
    let mut components = path.components();
    folder
        .components()
        .all(|part| components.next().map(name) == Some(name(part)))
}

/// Whether this machine's disks compare names whatever their case, as a Mac's and Windows' do by default.
pub const fn names_ignore_case() -> bool {
    cfg!(any(target_os = "macos", windows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_within_a_folder_a_component_at_a_time() {
        assert!(within_temporary(
            Path::new("/tmp/x"),
            Path::new("/tmp"),
            false
        ));
        assert!(within_temporary(
            Path::new("/tmp"),
            Path::new("/tmp"),
            false
        ));
        assert!(!within_temporary(
            Path::new("/tmpfiles/x"),
            Path::new("/tmp"),
            false
        ));
        assert!(!within_temporary(
            Path::new("/var"),
            Path::new("/var/tmp"),
            false
        ));
    }

    #[test]
    fn case_is_ignored_only_where_asked() {
        assert!(within_temporary(
            Path::new("/Private/Tmp/x"),
            Path::new("/private/tmp"),
            true
        ));
        assert!(!within_temporary(
            Path::new("/Private/Tmp/x"),
            Path::new("/private/tmp"),
            false
        ));
    }

    #[test]
    fn a_root_or_no_path_holds_nothing() {
        let path = if cfg!(windows) {
            r"C:\Users\someone\x"
        } else {
            "/home/someone/x"
        };
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        assert!(!within_temporary(Path::new(path), Path::new(root), true));
        assert!(!within_temporary(Path::new(path), Path::new(""), true));
    }
}
