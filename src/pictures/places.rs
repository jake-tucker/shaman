//! Where the Server reads a name a Message gives a picture from (ADR-0086):
//! the paths it tries, in order; or that it is refused, which an image's
//! entry says it could not be read; or that it is no name of a file at all.
//!
//! | Written | Read as |
//! | --- | --- |
//! | An absolute path | As written |
//! | `~/…` | The Server's home; `~user` is refused |
//! | `file:` with no host or `localhost` | Its path, percent-encoding undone; another host is refused |
//! | A plain path | As written, then with percent-encoding undone where that differs |
//! | A relative path | From the Execution Directory, then from the root of the Worktree holding it |
//! | Any other scheme, `data:` among them | No file's name |
//!
//! One letter before a colon is a drive and not a scheme. A name with no
//! directory in it is no file's name: nothing is searched for. A name spelt
//! as a path on a host is refused, however it reached that spelling, so
//! nothing an Agent writes has the Server reach a host it was not already
//! working on. A relative name is read from a place that is itself on a
//! host, such as an Execution Directory on a share, as any other is, but for
//! one climbing above that share's root. The Server alone interprets a name,
//! by its own platform's paths: on Windows a `\` is a separator as `/` is,
//! `~\…` is the home as `~/…` is, a `file:` URL's `/C:/…` is the drive's path
//! `C:/…`, a name opening with two separators, a UNC path such as
//! `\\host\share\…` or `//host/share/…` or any verbatim or device path, is
//! spelt as on a host, and a drive with no root, `C:docs\a.png`, names no
//! file, since only the Server process's own current directory could give
//! it a meaning. Elsewhere a path opening `//` is the root's, as POSIX
//! systems read it, and is on none.

use std::path::{Path, PathBuf, is_separator};

/// The places a Session stood in as its Message stopped being written,
/// which a name is read against.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Places {
    /// The Server's home, which `~` names; none where the platform knows
    /// none, and then nothing under `~` is read.
    pub(crate) home: Option<PathBuf>,
    /// The Session's Execution Directory then.
    pub(crate) execution_directory: PathBuf,
    /// The root of the Worktree holding that directory, where one does.
    pub(crate) worktree_root: Option<PathBuf>,
}

/// How a name is read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Reading {
    /// The paths it is read from, in the order tried, the first holding a
    /// regular file deciding.
    From(Vec<PathBuf>),
    /// It names a file the Server does not read: another user's home, a
    /// home where none is known, a file on a host it is spelt as being on,
    /// or one climbing off the host its place is on.
    Refused,
    /// It names no file: an address on the web, another scheme, a name
    /// with no directory, or on Windows a drive with no root.
    NoFile,
}

/// How `name` is read against `places`.
pub(crate) fn reading(name: &str, places: &Places) -> Reading {
    let bases = std::iter::once(places.execution_directory.as_path())
        .chain(places.worktree_root.as_deref())
        .collect::<Vec<_>>();
    if let Some(scheme) = scheme(name) {
        return if scheme.eq_ignore_ascii_case("file") {
            file_url_path(&name[scheme.len() + 1..])
                .map_or(Reading::Refused, |path| read_from(&bases, &[path]))
        } else {
            Reading::NoFile
        };
    }
    let written = [name.to_owned()]
        .into_iter()
        .chain(decoded(name).filter(|decoded| decoded != name))
        .collect::<Vec<_>>();
    if name.starts_with('~') {
        // What follows `~` and its separator, read from the home; `~user`
        // names another user's, which is never read.
        let (Some(home), Some(beneath_home)) = (
            places.home.as_deref(),
            written
                .iter()
                .map(|written| {
                    crate::paths::beneath_home(written)?
                        .to_str()
                        .map(str::to_owned)
                })
                .collect::<Option<Vec<_>>>(),
        ) else {
            return Reading::Refused;
        };
        return read_from(&[home], &beneath_home);
    }
    if !name.chars().any(is_separator) {
        return Reading::NoFile;
    }
    read_from(&bases, &written)
}

/// How a path a Tool read a picture from is read (ADR-0088): the file
/// Codex's `view_image` showed its Model, or the one a generated picture was
/// saved to. Its Provider names it as an absolute path it has already
/// resolved, so it is read where it stands, as an absolute name a Message
/// gives is, and refused where it is spelt as on a host, as a Message's is.
/// One that is not absolute is refused too: only the Provider knew what it
/// was relative to. `None` where it is refused.
pub(crate) fn reading_a_tools_path(path: &str) -> Option<PathBuf> {
    let named = Path::new(path);
    (!is_spelt_on_a_host(path) && named.is_absolute()).then(|| named.to_path_buf())
}

/// How `written` is read from `bases`: each where it stands where it is
/// absolute, and otherwise from each base in turn; refused where every way
/// of reading it is, and naming no file where none names one.
fn read_from(bases: &[&Path], written: &[String]) -> Reading {
    let mut paths = Vec::new();
    let mut refused = false;
    for base in bases {
        for written in written {
            match joined(base, written) {
                Joined::Read(path) => {
                    if !paths.contains(&path) {
                        paths.push(path);
                    }
                }
                Joined::Refused => refused = true,
                Joined::NoFile => {}
            }
        }
    }
    match (paths.is_empty(), refused) {
        (false, _) => Reading::From(paths),
        (true, true) => Reading::Refused,
        (true, false) => Reading::NoFile,
    }
}

/// How one spelling of a name is read from one base.
enum Joined {
    Read(PathBuf),
    /// It is spelt as a path on a host, or climbs off the host its base is
    /// on.
    Refused,
    /// It names a drive and no root, which only a process's own current
    /// directory on that drive could give a meaning to.
    NoFile,
}

fn joined(base: &Path, written: &str) -> Joined {
    if is_spelt_on_a_host(written) {
        return Joined::Refused;
    }
    let path = Path::new(written);
    if is_drive_relative(path) {
        return Joined::NoFile;
    }
    if path.is_absolute() {
        return Joined::Read(path.to_path_buf());
    }
    let joined = base.join(path);
    if climbs_off_its_host(&joined) {
        Joined::Refused
    } else {
        Joined::Read(joined)
    }
}

/// Whether `written` is spelt as a path on a host: on Windows, one opening
/// with two separators, which is a UNC path, `\\host\share\…` or
/// `//host/share/…`, or a verbatim or device path such as `\\?\UNC\…`,
/// `\\.\UNC\…` or `\\?\GLOBALROOT\…`, any of which may reach one; told by
/// its text, before Windows is asked to read a prefix, since `/\host\…`
/// reads as none.
#[cfg(windows)]
fn is_spelt_on_a_host(written: &str) -> bool {
    let mut characters = written.chars();
    characters.next().is_some_and(is_separator) && characters.next().is_some_and(is_separator)
}

/// Off Windows no spelling names a host: `//host/…` is `/host/…`.
#[cfg(not(windows))]
fn is_spelt_on_a_host(_written: &str) -> bool {
    false
}

/// Whether `path` names a drive and no root, as `C:docs\a.png` does: on
/// Windows only.
#[cfg(windows)]
fn is_drive_relative(path: &Path) -> bool {
    use std::path::Component;
    matches!(path.components().next(), Some(Component::Prefix(_))) && !path.has_root()
}

#[cfg(not(windows))]
fn is_drive_relative(_path: &Path) -> bool {
    false
}

/// Whether `path` is on a host: on Windows, a UNC path, verbatim or not,
/// whose server may be any host on the network.
#[cfg(windows)]
pub(crate) fn is_on_a_host(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    )
}

/// Off Windows no path is on a host: `//host/…` is `/host/…`. What is
/// mounted from one, `/net/host/…` among them, is not told by its path.
#[cfg(not(windows))]
pub(crate) fn is_on_a_host(_path: &Path) -> bool {
    false
}

/// Whether `path`, a relative name joined to a place on a host, climbs above
/// the root of the share that place is on, as `..` past it would, and so
/// could reach a share or a host the place is not on. Nowhere else does a
/// joined name leave its place's host: a root-relative name stays on its
/// share, and one with a drive is on that drive.
fn climbs_off_its_host(path: &Path) -> bool {
    use std::path::Component;
    if !is_on_a_host(path) {
        return false;
    }
    let mut depth = 0_usize;
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => depth = 0,
            Component::CurDir => {}
            Component::ParentDir => match depth.checked_sub(1) {
                Some(up) => depth = up,
                None => return true,
            },
            Component::Normal(_) => depth += 1,
        }
    }
    false
}

/// The scheme `name` opens with, as a URL's does: a letter, then letters,
/// digits, `+`, `-` or `.`, then a colon. One letter alone before the colon
/// is a drive and no scheme.
fn scheme(name: &str) -> Option<&str> {
    let (scheme, _) = name.split_once(':')?;
    let mut characters = scheme.chars();
    let first = characters.next()?;
    (first.is_ascii_alphabetic()
        && scheme.len() > 1
        && characters
            .all(|character| character.is_ascii_alphanumeric() || "+-.".contains(character)))
    .then_some(scheme)
}

/// The path a `file:` URL names, after its `file:`: one with no host or with
/// `localhost`, its query and fragment taken off and its percent-encoding
/// undone. `None` for one naming another host, or holding no path.
fn file_url_path(rest: &str) -> Option<String> {
    let path = match rest.strip_prefix("//") {
        Some(authority_and_path) => {
            let slash = authority_and_path.find('/')?;
            let host = &authority_and_path[..slash];
            if !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) {
                return None;
            }
            &authority_and_path[slash..]
        }
        None if rest.starts_with('/') => rest,
        None => return None,
    };
    let path = path.split(['?', '#']).next().unwrap_or_default();
    Some(drive_path(decoded(path)?))
}

/// A `file:` URL's path as this platform reads it: on Windows, `/C:/…` is
/// the drive's `C:/…`.
#[cfg(windows)]
fn drive_path(path: String) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        path[1..].to_owned()
    } else {
        path
    }
}

#[cfg(not(windows))]
fn drive_path(path: String) -> String {
    path
}

/// `text` with its percent-encoding undone, where that spells a path: text,
/// and holding no NUL, which no file's name holds.
fn decoded(text: &str) -> Option<String> {
    String::from_utf8(crate::paths::percent_decoded(text))
        .ok()
        .filter(|decoded| !decoded.contains('\0'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A root of this platform's own, so an absolute fixture is absolute
    /// here: `/home/user` is a relative path on Windows.
    fn root() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\")
        } else {
            PathBuf::from("/")
        }
    }

    fn places() -> Places {
        Places {
            home: Some(root().join("home").join("reader")),
            execution_directory: root().join("work").join("acme").join("app"),
            worktree_root: Some(root().join("work").join("acme")),
        }
    }

    fn read(name: &str) -> Reading {
        reading(name, &places())
    }

    fn from(paths: impl IntoIterator<Item = PathBuf>) -> Reading {
        Reading::From(paths.into_iter().collect())
    }

    #[test]
    fn an_absolute_path_is_read_as_written_and_then_percent_decoded() {
        let absolute = root().join("tmp").join("shot%20one.png");
        assert_eq!(
            read(absolute.to_str().unwrap()),
            from([absolute.clone(), root().join("tmp").join("shot one.png")])
        );
        let plain = root().join("tmp").join("shot.png");
        assert_eq!(read(plain.to_str().unwrap()), from([plain]));
    }

    /// A Tool's path is the Provider's own, already resolved: read as it
    /// stands, never percent-decoded, never joined to a place.
    #[test]
    fn a_tools_path_is_read_where_it_stands_and_only_where_it_is_absolute() {
        let absolute = root().join("tmp").join("shot%20one.png");
        assert_eq!(
            reading_a_tools_path(absolute.to_str().unwrap()),
            Some(absolute)
        );
        for relative in ["shot.png", "docs/shot.png", "~/shot.png", ""] {
            assert_eq!(reading_a_tools_path(relative), None, "{relative}");
        }
        if cfg!(windows) {
            for on_a_host in [
                r"\\host\share\a.png",
                r"//host/share/a.png",
                r"\\?\C:\a.png",
            ] {
                assert_eq!(reading_a_tools_path(on_a_host), None, "{on_a_host}");
            }
        } else {
            assert_eq!(
                reading_a_tools_path("//host/share/a.png"),
                Some(PathBuf::from("//host/share/a.png")),
                "off Windows `//` is the root's"
            );
        }
    }

    #[test]
    fn a_relative_path_is_read_from_the_execution_directory_and_then_the_worktree_root() {
        let places = places();
        let worktree = places.worktree_root.clone().unwrap();
        assert_eq!(
            read("docs/a b.png"),
            from([
                places.execution_directory.join("docs/a b.png"),
                worktree.join("docs/a b.png"),
            ])
        );
        assert_eq!(
            read("docs/a%20b.png"),
            from([
                places.execution_directory.join("docs/a%20b.png"),
                places.execution_directory.join("docs/a b.png"),
                worktree.join("docs/a%20b.png"),
                worktree.join("docs/a b.png"),
            ])
        );
        let outside = Places {
            worktree_root: None,
            ..places.clone()
        };
        assert_eq!(
            reading("./a.png", &outside),
            from([places.execution_directory.join("./a.png")])
        );
    }

    #[test]
    fn home_is_read_for_a_tilde_and_another_users_is_refused() {
        let home = places().home.unwrap();
        assert_eq!(
            read("~/Pictures/team%20photo.jpg"),
            from([
                home.join("Pictures/team%20photo.jpg"),
                home.join("Pictures/team photo.jpg"),
            ])
        );
        assert_eq!(read("~reader/Pictures/team.jpg"), Reading::Refused);
        let homeless = Places {
            home: None,
            ..places()
        };
        assert_eq!(reading("~/a.png", &homeless), Reading::Refused);
    }

    #[test]
    fn a_file_url_with_no_host_or_localhost_is_its_decoded_path_and_another_hosts_is_refused() {
        let expected = if cfg!(windows) {
            // A path with no drive is read on the drive of the place it is
            // read from, as Windows reads one.
            from([PathBuf::from(r"C:\tmp\a b.png")])
        } else {
            from([PathBuf::from("/tmp/a b.png")])
        };
        assert_eq!(read("file:///tmp/a%20b.png"), expected);
        assert_eq!(read("FILE://localhost/tmp/a%20b.png"), expected);
        assert_eq!(read("file:/tmp/a%20b.png?raw=1#top"), expected);
        assert_eq!(read("file://server/tmp/a.png"), Reading::Refused);
        assert_eq!(read("file:a.png"), Reading::Refused);
        assert_eq!(read("file://"), Reading::Refused);
    }

    #[cfg(windows)]
    #[test]
    fn on_windows_a_file_urls_drive_and_a_backslash_are_read_as_windows_reads_them() {
        assert_eq!(
            read("file:///C:/Users/reader/a%20b.png"),
            from([PathBuf::from("C:/Users/reader/a b.png")])
        );
        assert_eq!(
            read(r"C:\Users\reader\a.png"),
            from([PathBuf::from(r"C:\Users\reader\a.png")])
        );
        assert_eq!(
            read(r"docs\a.png"),
            from([
                places().execution_directory.join(r"docs\a.png"),
                places().worktree_root.unwrap().join(r"docs\a.png"),
            ])
        );
        assert_eq!(
            read(r"~\Pictures\a.png"),
            from([places().home.unwrap().join(r"Pictures\a.png")])
        );
        // A drive with no directory names no directory.
        assert_eq!(read("C:a.png"), Reading::NoFile);
        // A drive and no root has a meaning only from the Server's own
        // current directory on that drive, which is no place the Session
        // stood.
        assert_eq!(read(r"C:docs\a.png"), Reading::NoFile);
        assert_eq!(read("file:///C:docs/a.png"), Reading::NoFile);
    }

    /// A name spelt as a path on a host is refused, however it came to be.
    #[cfg(windows)]
    #[test]
    fn on_windows_a_path_reaching_another_host_is_refused_however_it_is_spelt() {
        for name in [
            r"\\server\share\a.png",
            "//server/share/a.png",
            r"\\?\UNC\server\share\a.png",
            r"\\localhost\pipe\a.png",
            "file:////server/share/a.png",
            "file://localhost//server/share/a.png",
            // Its decoded path, `/\\server\share\a.png`, has no prefix to
            // std, so its spelling is what refuses it.
            "file:///%5C%5Cserver%5Cshare%5Ca.png",
            r"\\server\share\a%20b.png",
            // Verbatim and device spellings of a share, `Verbatim("unc")`,
            // `DeviceNS("UNC")` and `Verbatim("GLOBALROOT")` to std, and any
            // other verbatim path, a drive's among them.
            r"\\?\unc\server\share\a.png",
            r"\\.\UNC\server\share\a.png",
            r"\\?\GLOBALROOT\Device\Mup\server\share\a.png",
            r"\\?\C:\a.png",
        ] {
            assert_eq!(read(name), Reading::Refused, "{name}");
        }
        // Written with no separator, it names no directory, and so no file.
        assert_eq!(read("%5C%5Cserver%5Cshare%5Ca.png"), Reading::NoFile);
        assert!(is_on_a_host(Path::new(r"\\server\share\a.png")));
        assert!(!is_on_a_host(Path::new(r"\\?\C:\a.png")));
        assert!(!is_on_a_host(Path::new(r"C:\a.png")));
    }

    /// A Session already working on a share has its relative names read
    /// there, from its Execution Directory and its Worktree's root, as any
    /// other's are. A name spelt as a path on a host is refused even naming
    /// that very share, and nothing joined there climbs off it.
    #[cfg(windows)]
    #[test]
    fn on_windows_a_relative_name_is_read_on_the_share_its_session_works_on_and_never_off_it() {
        let on_a_share = Places {
            home: Some(PathBuf::from(r"\\server\profiles\reader")),
            execution_directory: PathBuf::from(r"\\server\share\work\app"),
            worktree_root: Some(PathBuf::from(r"\\server\share\work")),
        };
        let read = |name: &str| reading(name, &on_a_share);
        assert_eq!(
            read(r"docs\a.png"),
            from([
                PathBuf::from(r"\\server\share\work\app\docs\a.png"),
                PathBuf::from(r"\\server\share\work\docs\a.png"),
            ])
        );
        assert_eq!(
            read(r"..\a.png"),
            from([
                PathBuf::from(r"\\server\share\work\app\..\a.png"),
                PathBuf::from(r"\\server\share\work\..\a.png"),
            ]),
            "a climb that stays within the share is read"
        );
        assert_eq!(
            read(r"..\..\a.png"),
            from([PathBuf::from(r"\\server\share\work\app\..\..\a.png")]),
            "from the Worktree's root the same climb leaves the share"
        );
        assert_eq!(
            read(r"..\..\..\other\a.png"),
            Reading::Refused,
            "nothing joined there climbs off the share"
        );
        assert_eq!(
            read("~/Pictures/a.png"),
            from([PathBuf::from(r"\\server\profiles\reader\Pictures\a.png")]),
            "a home on a share is read as the home"
        );
        assert_eq!(read(r"~\..\..\..\other\a.png"), Reading::Refused);
        // A root-relative name stays on the share it is joined to.
        assert_eq!(
            read(r"\other\a.png"),
            from([PathBuf::from(r"\\server\share\other\a.png")])
        );
        // A drive-relative name is joined to nothing, and names no file.
        assert_eq!(read(r"C:docs\a.png"), Reading::NoFile);
        // Spelt as on a host, it is refused, even naming this very share.
        for name in [
            r"\\server\share\work\app\docs\a.png",
            "//server/share/work/app/docs/a.png",
            r"\\other\share\a.png",
            "//other/share/a.png",
            r"\\?\UNC\other\share\a.png",
            "file:////other/share/a.png",
        ] {
            assert_eq!(read(name), Reading::Refused, "{name}");
        }
        // Decoded to a path on a host, the decoding is not read, though the
        // name as written still is, from the share.
        let Reading::From(as_written) = read("%5C%5Cother%5Cshare/a.png") else {
            panic!("the name as written is relative, and read");
        };
        assert!(
            as_written
                .iter()
                .all(|path| path.starts_with(r"\\server\share\work")),
            "{as_written:?}"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn off_windows_a_drive_is_a_plain_relative_path_a_backslash_no_separator_and_no_path_a_host() {
        assert_eq!(
            read("C:/Users/reader/a.png"),
            from([
                places().execution_directory.join("C:/Users/reader/a.png"),
                places()
                    .worktree_root
                    .unwrap()
                    .join("C:/Users/reader/a.png"),
            ])
        );
        assert_eq!(read(r"C:\Users\reader\a.png"), Reading::NoFile);
        assert_eq!(read(r"~\Pictures\a.png"), Reading::Refused);
        // POSIX reads `//server` as the root's `server`, so nothing is sent
        // to a host named so.
        assert_eq!(
            read("//server/share/a.png"),
            from([PathBuf::from("//server/share/a.png")])
        );
        assert!(!is_on_a_host(Path::new("//server/share/a.png")));
    }

    #[test]
    fn any_other_scheme_names_no_file_and_a_drive_is_none() {
        for name in [
            "https://example.com/a.png",
            "data:image/png;base64,iVBORw0KGgo=",
            "mailto:a@example.com",
            "docs:v2/a.png",
            "x-shaman+a.b:/a.png",
        ] {
            assert_eq!(read(name), Reading::NoFile, "{name}");
        }
        assert_eq!(scheme("C:/a.png"), None);
        assert_eq!(scheme("1a:/a.png"), None);
        assert_eq!(scheme("https://a"), Some("https"));
    }

    #[test]
    fn a_name_with_no_directory_names_no_file() {
        assert_eq!(read("revenue.png"), Reading::NoFile);
        assert_eq!(read("design notes.png"), Reading::NoFile);
        assert_eq!(read(""), Reading::NoFile);
    }

    #[test]
    fn percent_decoding_spells_a_path_only_where_it_comes_to_text_holding_no_nul() {
        assert_eq!(decoded("a%20b%2Fc"), Some("a b/c".to_owned()));
        assert_eq!(decoded("100%"), Some("100%".to_owned()));
        assert_eq!(decoded("%zz%2"), Some("%zz%2".to_owned()));
        assert_eq!(decoded("%C3%A9"), Some("é".to_owned()));
        assert_eq!(decoded("%FF"), None);
        assert_eq!(decoded("a%00.png"), None);
        let nul = root().join("tmp").join("a%00.png");
        assert_eq!(read(nul.to_str().unwrap()), from([nul.clone()]));
    }
}
