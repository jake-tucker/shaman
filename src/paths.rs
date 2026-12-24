//! The one reading of a directory Shaman stores, compares, and hands to tools.

use std::{
    io,
    path::{Path, PathBuf},
};

use crate::protocol::WorkspacePaths;

/// The canonical reading of `path`, resolved through symlinks and relative
/// waypoints so that two ways of naming one directory cannot become two
/// Workspaces, two Repositories, or two Execution Directories.
///
/// This is deliberately not `std::fs::canonicalize`. On Windows that answers
/// an extended-length path — `\\?\C:\…` — and the verbatim prefix costs far
/// more than the display noise it resembles. Git accepts such a path to read
/// at, so Repository discovery succeeds against one, but refuses it as a
/// creation target: `git init` and `git worktree add` both fail with
/// `Invalid argument` on a path Shaman had just discovered a Repository
/// through, which is enough to break Worktree preparation outright. A
/// [`WorkspaceId`](crate::protocol::WorkspaceId) is also hashed from the
/// path, so `\\?\C:\src\shaman` and `C:\src\shaman` would be two identities for
/// one directory, and every association keyed by one would be invisible to
/// the other.
///
/// The `dunce` crate answers the ordinary Win32 spelling wherever it can
/// express the same path, and keeps the verbatim prefix only where it is
/// genuinely required — beyond `MAX_PATH`, a reserved device name, some UNC
/// shapes — because there the prefix is the path rather than an embellishment
/// on it. On every other platform it is `std::fs::canonicalize` itself, so
/// Linux and macOS read exactly as before.
///
/// This does not make the display-side stripping in
/// [`WorkspacePaths`](crate::protocol::WorkspacePaths) redundant: a Remote
/// Windows Server may still send a genuinely verbatim path, and a Client
/// spells what it is given rather than what it can resolve locally.
pub fn canonical(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    dunce::canonicalize(path)
}

/// This machine's [`WorkspacePaths`], resolved once on the owning machine and
/// never against a Remote's paths on the Client. A home that cannot be
/// resolved is unknown for abbreviation.
pub fn discover_workspace_paths() -> WorkspacePaths {
    workspace_paths_from_home(dirs::home_dir().as_deref())
}

/// The [`WorkspacePaths`] of an explicit home on this Server's filesystem.
/// Keeping discovery outside this boundary also permits isolated home
/// fixtures in tests.
pub fn workspace_paths_from_home(home: Option<&Path>) -> WorkspacePaths {
    WorkspacePaths {
        home: home
            .and_then(|home| canonical(home).ok())
            .and_then(|home| home.into_os_string().into_string().ok()),
        ..WorkspacePaths::default()
    }
}

/// Makes the directory `name` directly beneath `root`, which must already
/// exist, and answers its path; a directory already there is left as it is.
///
/// This is how a Server makes anything inside its state or data directory.
/// Those roots are made once, before a Server starts, and never again: a
/// root removed while the Server runs means its state is gone, and the
/// Server stops for it (see `server::election`) rather than bringing it back.
/// Recursive creation would make the root again in the moments before the
/// Server notices, and leave it behind once the Server has stopped; making
/// only the one directory beneath fails instead, as making it in a parent
/// that is not there always does.
pub(crate) fn create_dir_beneath(root: &Path, name: &str) -> io::Result<PathBuf> {
    let dir = root.join(name);
    match std::fs::create_dir(&dir) {
        Ok(()) => Ok(dir),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(dir),
        Err(error) => Err(error),
    }
}

/// The path `path` names: beneath `home` where it begins with `~`, and as it
/// is spelled otherwise. `None` for one beginning with `~` where no home is
/// known, or naming another user's, which is never this Server's to read. A
/// Workspace Root, a Clone's destination and the command of a Provider
/// defined by hand are read so.
///
/// What follows the `~` is joined to the home part by part, so the path is
/// spelled with this platform's separator: `~/bin/x` is `C:\Users\a\bin\x` on
/// Windows, not `C:\Users\a\bin/x`, and reads the same as the path a caller
/// joins itself. Joined so, it loses what names no part: a trailing separator,
/// a `.` within it, and a separator doubled, as `~/a/./b//c/` is `~/a/b/c`.
pub(crate) fn expand_home(path: &str, home: Option<&Path>) -> Option<PathBuf> {
    if !path.starts_with('~') {
        return Some(PathBuf::from(path));
    }
    let beneath = beneath_home(path)?;
    let mut expanded = home?.to_owned();
    for part in beneath.components() {
        expanded.push(part);
    }
    Some(expanded)
}

/// What a path beginning with `~` names beneath the home: what follows the
/// `~` and its separator. `None` for one naming another user's home, `~user`,
/// or not beginning with `~` at all. A name a Message gives a picture is
/// read from the home so.
pub(crate) fn beneath_home(path: &str) -> Option<&Path> {
    Path::new(path).strip_prefix("~").ok()
}

/// The bytes `text` spells with each `%` and two hex digits read as the byte
/// they say; a `%` with no two hex digits after it stands as written. What
/// the bytes are read as is the caller's.
pub(crate) fn percent_decoded(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escape = (bytes[index] == b'%')
            .then(|| text.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = escape {
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    decoded
}

/// Whether `written` is spelt as a path on a host: on Windows, one opening
/// with two separators, which is a UNC path, `\\host\share\…` or
/// `//host/share/…`, or a verbatim or device path such as `\\?\UNC\…`,
/// `\\.\UNC\…` or `\\?\GLOBALROOT\…`, any of which may reach one; told by
/// its text, before Windows is asked to read a prefix, since `/\host\…`
/// reads as none.
#[cfg(windows)]
pub(crate) fn is_spelt_on_a_host(written: &str) -> bool {
    let mut characters = written.chars();
    characters.next().is_some_and(std::path::is_separator)
        && characters.next().is_some_and(std::path::is_separator)
}

/// Off Windows no spelling names a host: `//host/…` is `/host/…`.
#[cfg(not(windows))]
pub(crate) fn is_spelt_on_a_host(_written: &str) -> bool {
    false
}

/// Whether `path` names a drive and no root, as `C:docs\a.png` does: on
/// Windows only.
#[cfg(windows)]
pub(crate) fn is_drive_relative(path: &Path) -> bool {
    use std::path::Component;
    matches!(path.components().next(), Some(Component::Prefix(_))) && !path.has_root()
}

#[cfg(not(windows))]
pub(crate) fn is_drive_relative(_path: &Path) -> bool {
    false
}

/// Whether `path` names a device, a pipe or a stream as Windows reads one,
/// none of them a regular file, and a device or a pipe one that even looking
/// at would open: anything in its namespace of devices, `\\.\…` or a `\\?\`
/// that names no drive; a file named as a legacy device is, `NUL.png`,
/// `docs\COM1.png` or `COM1:a.png`, in any directory; and any file name
/// holding a `:`, which no regular file's does: what follows it is a stream
/// of the file before it, `chart.png:hidden`, or, before Windows 11, ends a
/// device's name.
#[cfg(windows)]
pub(crate) fn names_a_device(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let in_device_namespace = matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::DeviceNS(_) | Prefix::Verbatim(_))
    );
    in_device_namespace
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.contains(':') || is_a_legacy_device_name(name))
}

/// Off Windows a device is looked at like any file, and is no regular one.
#[cfg(not(windows))]
pub(crate) fn names_a_device(_path: &Path) -> bool {
    false
}

/// Whether a file named `name` is one of the devices Windows keeps a name
/// for in every directory, whatever follows the first `.` or `:` that ends
/// it.
#[cfg(any(windows, test))]
pub(crate) fn is_a_legacy_device_name(name: &str) -> bool {
    let stem = name
        .split(['.', ':'])
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) {
        return true;
    }
    let mut characters = stem.chars();
    let numbered = characters.by_ref().take(3).collect::<String>();
    let number = characters.collect::<Vec<_>>();
    (numbered == "COM" || numbered == "LPT")
        && matches!(number.as_slice(), [digit] if digit.is_ascii_digit() || "¹²³".contains(*digit))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_path_beneath_the_home_is_spelled_as_this_platform_spells_it() {
        let home = if cfg!(windows) {
            std::path::PathBuf::from(r"C:\Users\someone")
        } else {
            std::path::PathBuf::from("/home/someone")
        };
        let expanded = super::expand_home("~/bin/my-agent", Some(&home)).expect("a home");
        assert_eq!(
            expanded.as_os_str(),
            home.join("bin").join("my-agent").as_os_str()
        );
        assert_eq!(
            super::expand_home("~", Some(&home))
                .expect("a home")
                .as_os_str(),
            home.as_os_str()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_home_reached_through_a_link_is_known_by_where_it_stands() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let alias = root.path().join("home-alias");
        std::os::unix::fs::symlink(&home, &alias).unwrap();

        assert_eq!(
            super::workspace_paths_from_home(Some(&alias))
                .home
                .as_deref(),
            super::canonical(&home).unwrap().to_str()
        );
    }

    #[test]
    fn a_canonical_reading_resolves_the_waypoints_a_spelling_took() {
        let directory = tempfile::tempdir().expect("create a directory to read");
        std::fs::create_dir(directory.path().join("sub")).expect("create the waypoint");
        assert_eq!(
            super::canonical(directory.path().join("sub").join(".."))
                .expect("read the waypointed spelling"),
            super::canonical(directory.path()).expect("read the direct spelling"),
        );
    }

    /// An ordinary Windows directory reads as an ordinary Windows path. Were
    /// the verbatim prefix to come back, Git would refuse to create anything
    /// at the reading and one Workspace would answer to two identities.
    #[cfg(windows)]
    #[test]
    fn a_canonical_reading_carries_no_verbatim_prefix() {
        let directory = tempfile::tempdir().expect("create a directory to read");
        let canonical = super::canonical(directory.path()).expect("read the directory");
        assert!(
            !canonical.to_string_lossy().starts_with(r"\\?\"),
            "canonical reading kept a verbatim prefix: {}",
            canonical.display()
        );
    }

    /// A directory is made beneath a root that exists, and one already there
    /// is kept; beneath a root that is gone, nothing is made, the root least
    /// of all.
    #[test]
    fn a_directory_is_made_beneath_its_root_only_while_the_root_exists() {
        let root = tempfile::tempdir().expect("create the root");
        let made = super::create_dir_beneath(root.path(), "beneath").expect("make beneath");
        assert!(made.is_dir());
        super::create_dir_beneath(root.path(), "beneath").expect("keep what is there");

        let removed = root.path().join("removed");
        let error = super::create_dir_beneath(&removed, "beneath")
            .expect_err("nothing is made beneath a root that is gone");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(!removed.exists(), "the root was made again");
    }
}
