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
//! directory in it is no file's name: nothing is searched for. A path that
//! reaches another host is refused however it was spelt, so reading a name
//! never sends anything to one. The Server alone interprets a name, by its
//! own platform's paths: on Windows a `\` is a separator as `/` is, `~\…` is
//! the home as `~/…` is, a `file:` URL's `/C:/…` is the drive's path `C:/…`,
//! and a UNC path, `\\host\share\…`, `//host/share/…` or `\\?\UNC\…`,
//! reaches a host. Elsewhere a path opening `//` is the root's, as POSIX
//! systems read it, and reaches no host.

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
    /// home where none is known, or a file on another host.
    Refused,
    /// It names no file: an address on the web, another scheme, or a name
    /// with no directory.
    NoFile,
}

/// How `name` is read against `places`.
pub(crate) fn reading(name: &str, places: &Places) -> Reading {
    if let Some(scheme) = scheme(name) {
        return if scheme.eq_ignore_ascii_case("file") {
            file_url_path(&name[scheme.len() + 1..])
                .map_or(Reading::Refused, |path| places.paths_for(&[path]))
        } else {
            Reading::NoFile
        };
    }
    let written = [name.to_owned()]
        .into_iter()
        .chain(decoded(name).filter(|decoded| decoded != name))
        .collect::<Vec<_>>();
    if name.starts_with('~') {
        let Some(paths) = written
            .iter()
            .map(|written| crate::paths::expand_home(written, places.home.as_deref()))
            .collect::<Option<Vec<_>>>()
        else {
            return Reading::Refused;
        };
        return local(paths);
    }
    if !name.chars().any(is_separator) {
        return Reading::NoFile;
    }
    places.paths_for(&written)
}

impl Places {
    /// How `written` is read: each where it stands where it is absolute, and
    /// otherwise from the Execution Directory and then from the Worktree's
    /// root.
    fn paths_for(&self, written: &[String]) -> Reading {
        let mut paths = Vec::new();
        let bases = std::iter::once(self.execution_directory.as_path())
            .chain(self.worktree_root.as_deref())
            .collect::<Vec<_>>();
        for base in bases {
            for written in written {
                let path = Path::new(written);
                let path = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    base.join(path)
                };
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
        local(paths)
    }
}

/// `paths` read, but for those reaching another host; refused where every
/// one does.
fn local(paths: Vec<PathBuf>) -> Reading {
    let paths = paths
        .into_iter()
        .filter(|path| !reaches_a_host(path))
        .collect::<Vec<_>>();
    if paths.is_empty() {
        Reading::Refused
    } else {
        Reading::From(paths)
    }
}

/// Whether reading `path` would reach another host: on Windows, a UNC path,
/// verbatim or not, whose server may be any host on the network.
#[cfg(windows)]
pub(crate) fn reaches_a_host(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    )
}

/// Off Windows no path names a host: `//host/…` is `/host/…`. What is
/// mounted from one, `/net/host/…` among them, is not told by its path.
#[cfg(not(windows))]
pub(crate) fn reaches_a_host(_path: &Path) -> bool {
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
    }

    /// Nothing a Message names reaches another host, however it is spelt.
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
            "file:///%5C%5Cserver%5Cshare%5Ca.png",
            r"\\server\share\a%20b.png",
        ] {
            assert_eq!(read(name), Reading::Refused, "{name}");
        }
        // Written with no separator, it names no directory, and so no file.
        assert_eq!(read("%5C%5Cserver%5Cshare%5Ca.png"), Reading::NoFile);
        assert!(reaches_a_host(Path::new(r"\\server\share\a.png")));
        assert!(!reaches_a_host(Path::new(r"\\?\C:\a.png")));
        assert!(!reaches_a_host(Path::new(r"C:\a.png")));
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
        assert!(!reaches_a_host(Path::new("//server/share/a.png")));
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
