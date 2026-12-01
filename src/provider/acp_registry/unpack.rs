//! Unpacking what a `binary` install downloads, in pure Rust: a `.tar.gz` or `.tgz`, a
//! `.tar.bz2` or `.tbz2`, a `.zip`, or the executable itself. An installer package —
//! `.dmg`, `.pkg`, `.deb`, `.rpm`, `.msi`, `.appimage` — is refused, since installing one would
//! run the platform's installer rather than unpack a program Shaman launches.
//!
//! Nothing an archive holds may land outside the directory it is unpacked into: an entry
//! naming an absolute path or climbing out with `..` refuses the whole archive, and so does a
//! link leading outside it. The executable an entry names is found within that directory once
//! everything is unpacked, through any links inside it, and refused where it leads outside.

use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

use reqwest::Url;

/// What a download is, as the path of the URL it came from says.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ArchiveKind {
    TarGz,
    TarBz2,
    Zip,
    /// The executable itself, whatever its name: `.exe`, or no extension at all.
    Raw,
}

/// The installer packages a `binary` install refuses.
const INSTALLER_EXTENSIONS: [&str; 6] = [".dmg", ".pkg", ".deb", ".rpm", ".msi", ".appimage"];

/// Why what was downloaded could not be unpacked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UnpackFailure {
    /// It is an installer package, named by its extension.
    Installer(String),
    /// An entry, named, would land outside the directory it is unpacked into.
    Escapes(String),
    /// The archive could not be read.
    Unreadable(String),
    /// The executable the entry names is not in it.
    MissingCommand(String),
    /// The executable the entry names leads outside the directory it is unpacked into.
    CommandEscapes(String),
    /// The executable the entry names is no path within an archive at all.
    MalformedCommand(String),
    /// Unpacking failed on this machine's own files.
    Io(String),
}

impl std::fmt::Display for UnpackFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Installer(extension) => write!(
                formatter,
                "the registry offers it as a {extension} installer, which Shaman does not run"
            ),
            Self::Escapes(entry) => write!(
                formatter,
                "its archive holds `{entry}`, which would land outside where it is installed"
            ),
            Self::Unreadable(why) => write!(formatter, "its archive could not be read: {why}"),
            Self::MissingCommand(command) => {
                write!(formatter, "its archive holds no `{command}` to launch")
            }
            Self::CommandEscapes(command) => write!(
                formatter,
                "`{command}` in its archive leads outside where it is installed"
            ),
            Self::MalformedCommand(command) => write!(
                formatter,
                "the registry names `{command}` to launch, which is no path within its archive"
            ),
            Self::Io(why) => write!(formatter, "it could not be unpacked: {why}"),
        }
    }
}

fn io_failure(error: io::Error) -> UnpackFailure {
    UnpackFailure::Io(error.to_string())
}

/// What `url` downloads, as the last segment of its path says, its query and fragment aside.
pub(crate) fn archive_kind(url: &Url) -> Result<ArchiveKind, UnpackFailure> {
    let name = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if let Some(extension) = INSTALLER_EXTENSIONS
        .iter()
        .find(|extension| name.ends_with(*extension))
    {
        return Err(UnpackFailure::Installer((*extension).to_owned()));
    }
    Ok(if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        ArchiveKind::TarGz
    } else if name.ends_with(".tar.bz2") || name.ends_with(".tbz2") {
        ArchiveKind::TarBz2
    } else if name.ends_with(".zip") {
        ArchiveKind::Zip
    } else {
        ArchiveKind::Raw
    })
}

/// The executable a Registry entry's `cmd` names, as a path relative to where it is unpacked:
/// separated by `/` or by `\` alike, since an entry for Windows may name
/// `./goose-package\goose.exe`, with every `.` dropped. `None` where it names nothing, an
/// absolute path, a drive, or climbs out with `..`.
pub(crate) fn relative_command(cmd: &str) -> Option<PathBuf> {
    if cmd.starts_with(['/', '\\']) {
        return None;
    }
    let mut relative = PathBuf::new();
    for part in cmd.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => return None,
            part if part.contains(':') || part.contains('\0') => return None,
            part => relative.push(part),
        }
    }
    (relative.components().next().is_some()).then_some(relative)
}

/// `relative`, a path [`relative_command`] answered, spelled with `/` on every platform.
pub(crate) fn command_key(relative: &Path) -> String {
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// `path`, an entry of an archive, as a path within the directory it is unpacked into, with
/// every `.` dropped; `None` where it is absolute or climbs out with `..`.
fn contained(path: &Path) -> Option<PathBuf> {
    let mut inside = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => inside.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(inside)
}

/// Whether a link at `entry`, within the directory unpacked into, leading to `target` stays
/// within that directory, read lexically.
fn link_stays_inside(entry: &Path, target: &Path) -> bool {
    if target.has_root() || target.is_absolute() {
        return false;
    }
    let mut depth: Vec<&std::ffi::OsStr> = entry
        .parent()
        .map(|parent| {
            parent
                .components()
                .filter_map(|component| match component {
                    Component::Normal(part) => Some(part),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    for component in target.components() {
        match component {
            Component::Normal(part) => depth.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if depth.pop().is_none() {
                    return false;
                }
            }
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

/// Unpacks `download`, a file of `kind`, into `into`, a directory of its own that exists and
/// holds nothing, then finds the executable `command` names within it and makes it executable.
/// Answers where that executable is.
pub(crate) fn unpack(
    kind: ArchiveKind,
    download: &Path,
    into: &Path,
    command: &Path,
) -> Result<PathBuf, UnpackFailure> {
    match kind {
        ArchiveKind::TarGz => {
            let file = fs::File::open(download).map_err(io_failure)?;
            unpack_tar(flate2::read::GzDecoder::new(io::BufReader::new(file)), into)?;
        }
        ArchiveKind::TarBz2 => {
            let file = fs::File::open(download).map_err(io_failure)?;
            unpack_tar(bzip2::read::BzDecoder::new(io::BufReader::new(file)), into)?;
        }
        ArchiveKind::Zip => unpack_zip(download, into)?,
        ArchiveKind::Raw => {
            let placed = into.join(command);
            if let Some(parent) = placed.parent() {
                fs::create_dir_all(parent).map_err(io_failure)?;
            }
            fs::copy(download, &placed).map_err(io_failure)?;
        }
    }
    locate_command(into, command)
}

fn unpack_tar(reader: impl Read, into: &Path) -> Result<(), UnpackFailure> {
    let unreadable = |error: io::Error| UnpackFailure::Unreadable(error.to_string());
    let mut archive = tar::Archive::new(reader);
    archive.set_preserve_permissions(false);
    archive.set_unpack_xattrs(false);
    archive.set_preserve_mtime(false);
    archive.set_overwrite(true);
    // No file comes out writable by anyone but its owner.
    archive.set_mask(0o022);
    for entry in archive.entries().map_err(unreadable)? {
        let mut entry = entry.map_err(unreadable)?;
        let path = entry.path().map_err(unreadable)?.into_owned();
        let named = path.to_string_lossy().into_owned();
        let Some(inside) = contained(&path) else {
            return Err(UnpackFailure::Escapes(named));
        };
        let kind = entry.header().entry_type();
        if kind.is_symlink() || kind.is_hard_link() {
            let target = entry
                .link_name()
                .map_err(unreadable)?
                .ok_or_else(|| UnpackFailure::Unreadable(format!("`{named}` links nowhere")))?
                .into_owned();
            let stays = if kind.is_symlink() {
                link_stays_inside(&inside, &target)
            } else {
                contained(&target).is_some()
            };
            if !stays {
                return Err(UnpackFailure::Escapes(named));
            }
            // Windows makes a link only for a user allowed to, so none is made there: an
            // archive for Windows names its executable as a file.
            if cfg!(windows) && kind.is_symlink() {
                continue;
            }
        } else if !(kind.is_file() || kind.is_dir() || kind.is_contiguous() || kind.is_gnu_sparse())
        {
            // A device, a FIFO, or a header of the archive's own, which unpacks nothing.
            continue;
        }
        if inside.as_os_str().is_empty() {
            continue;
        }
        // Refuses, too, an entry whose directory a link unpacked earlier leads outside.
        if !entry.unpack_in(into).map_err(io_failure)? {
            return Err(UnpackFailure::Escapes(named));
        }
    }
    Ok(())
}

fn unpack_zip(download: &Path, into: &Path) -> Result<(), UnpackFailure> {
    let unreadable = |error: zip::result::ZipError| UnpackFailure::Unreadable(error.to_string());
    let file = fs::File::open(download).map_err(io_failure)?;
    let mut archive = zip::ZipArchive::new(io::BufReader::new(file)).map_err(unreadable)?;
    let root = dunce::canonicalize(into).map_err(io_failure)?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(unreadable)?;
        let named = entry.name_raw().escape_ascii().to_string();
        // The zip crate reads `/etc/x` as `etc/x`; an archive naming an absolute path, or a
        // drive, is refused whole rather than read so.
        let raw = entry.name_raw();
        let absolute = raw.starts_with(b"/") || raw.starts_with(b"\\") || raw.get(1) == Some(&b':');
        let Some(inside) = entry
            .enclosed_name()
            .filter(|_| !absolute)
            .and_then(|path| contained(&path))
        else {
            return Err(UnpackFailure::Escapes(named));
        };
        if inside.as_os_str().is_empty() {
            continue;
        }
        let placed = into.join(&inside);
        if entry.is_dir() {
            fs::create_dir_all(&placed).map_err(io_failure)?;
            ensure_inside(&root, &placed, &named)?;
            continue;
        }
        if let Some(parent) = placed.parent() {
            fs::create_dir_all(parent).map_err(io_failure)?;
            ensure_inside(&root, parent, &named)?;
        }
        if entry.is_symlink() {
            let mut target = String::new();
            entry
                .read_to_string(&mut target)
                .map_err(|error| UnpackFailure::Unreadable(error.to_string()))?;
            if !link_stays_inside(&inside, Path::new(&target)) {
                return Err(UnpackFailure::Escapes(named));
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &placed).map_err(io_failure)?;
            continue;
        }
        let mut written = fs::File::create(&placed).map_err(io_failure)?;
        io::copy(&mut entry, &mut written)
            .map_err(|error| UnpackFailure::Unreadable(error.to_string()))?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt as _;
            written
                .set_permissions(fs::Permissions::from_mode(mode & 0o755))
                .map_err(io_failure)?;
        }
    }
    Ok(())
}

/// Refuses `path`, just made within `root`, where it resolves outside it through a link.
fn ensure_inside(root: &Path, path: &Path, named: &str) -> Result<(), UnpackFailure> {
    let resolved = dunce::canonicalize(path).map_err(io_failure)?;
    if resolved.starts_with(root) {
        Ok(())
    } else {
        Err(UnpackFailure::Escapes(named.to_owned()))
    }
}

/// The executable `command` names within `root`, which must be a file there, reached through
/// links that stay within it. Made executable on Unix.
pub(crate) fn locate_command(root: &Path, command: &Path) -> Result<PathBuf, UnpackFailure> {
    let key = command_key(command);
    let placed = root.join(command);
    let resolved = match dunce::canonicalize(&placed) {
        Ok(resolved) => resolved,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(UnpackFailure::MissingCommand(key));
        }
        Err(error) => return Err(io_failure(error)),
    };
    let root = dunce::canonicalize(root).map_err(io_failure)?;
    if !resolved.starts_with(&root) {
        return Err(UnpackFailure::CommandEscapes(key));
    }
    let metadata = fs::metadata(&resolved).map_err(io_failure)?;
    if !metadata.is_file() {
        return Err(UnpackFailure::MissingCommand(key));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = metadata.permissions().mode();
        fs::set_permissions(&resolved, fs::Permissions::from_mode(mode | 0o755))
            .map_err(io_failure)?;
    }
    Ok(placed)
}

#[cfg(test)]
pub(crate) mod fixtures {
    //! Archives built in memory, as a Registry entry's download would be.

    use std::io::Write as _;

    /// One entry of an archive built for a test.
    pub(crate) enum Item<'a> {
        File(&'a str, &'a [u8]),
        Dir(&'a str),
        Symlink(&'a str, &'a str),
    }

    pub(crate) fn tar(items: &[Item<'_>]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for item in items {
            let mut header = tar::Header::new_gnu();
            match item {
                Item::File(path, contents) => {
                    header.set_entry_type(tar::EntryType::Regular);
                    header.set_size(contents.len() as u64);
                    header.set_mode(0o644);
                    raw_path(&mut header, path);
                    header.set_cksum();
                    builder.append(&header, *contents).unwrap();
                }
                Item::Dir(path) => {
                    header.set_entry_type(tar::EntryType::Directory);
                    header.set_size(0);
                    header.set_mode(0o755);
                    raw_path(&mut header, path);
                    header.set_cksum();
                    builder.append(&header, std::io::empty()).unwrap();
                }
                Item::Symlink(path, target) => {
                    header.set_entry_type(tar::EntryType::Symlink);
                    header.set_size(0);
                    header.set_mode(0o777);
                    raw_path(&mut header, path);
                    let name = target.as_bytes();
                    header.as_old_mut().linkname[..name.len()].copy_from_slice(name);
                    header.set_cksum();
                    builder.append(&header, std::io::empty()).unwrap();
                }
            }
        }
        builder.into_inner().unwrap()
    }

    /// Writes `path` into the header as it is, `..` and all, which `Header::set_path` refuses.
    fn raw_path(header: &mut tar::Header, path: &str) {
        let name = path.as_bytes();
        let field = &mut header.as_old_mut().name;
        field.fill(0);
        field[..name.len()].copy_from_slice(name);
    }

    pub(crate) fn tar_gz(items: &[Item<'_>]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&tar(items)).unwrap();
        encoder.finish().unwrap()
    }

    pub(crate) fn tar_bz2(items: &[Item<'_>]) -> Vec<u8> {
        let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
        encoder.write_all(&tar(items)).unwrap();
        encoder.finish().unwrap()
    }

    pub(crate) fn zip(items: &[Item<'_>]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o644);
        for item in items {
            match item {
                Item::File(path, contents) => {
                    writer.start_file(*path, options).unwrap();
                    writer.write_all(contents).unwrap();
                }
                Item::Dir(path) => writer.add_directory(*path, options).unwrap(),
                Item::Symlink(path, target) => writer.add_symlink(*path, *target, options).unwrap(),
            }
        }
        writer.finish().unwrap().into_inner()
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use reqwest::Url;

    use super::{
        ArchiveKind, UnpackFailure, archive_kind, command_key, fixtures, fixtures::Item,
        relative_command, unpack,
    };

    fn kind(url: &str) -> Result<ArchiveKind, UnpackFailure> {
        archive_kind(&Url::parse(url).unwrap())
    }

    #[test]
    fn a_download_is_known_by_its_path_alone() {
        assert_eq!(kind("https://x.test/a.tar.gz"), Ok(ArchiveKind::TarGz));
        assert_eq!(kind("https://x.test/a.TGZ"), Ok(ArchiveKind::TarGz));
        assert_eq!(kind("https://x.test/a.tar.bz2"), Ok(ArchiveKind::TarBz2));
        assert_eq!(kind("https://x.test/a.tbz2"), Ok(ArchiveKind::TarBz2));
        assert_eq!(kind("https://x.test/a.zip?x=1#y"), Ok(ArchiveKind::Zip));
        assert_eq!(kind("https://x.test/a.exe"), Ok(ArchiveKind::Raw));
        assert_eq!(kind("https://x.test/bin/sigit"), Ok(ArchiveKind::Raw));
        assert_eq!(
            kind("https://x.test/download?file=a.tar.gz"),
            Ok(ArchiveKind::Raw)
        );
        for installer in ["dmg", "pkg", "deb", "rpm", "msi", "AppImage"] {
            assert_eq!(
                kind(&format!("https://x.test/a.{installer}")),
                Err(UnpackFailure::Installer(format!(
                    ".{}",
                    installer.to_ascii_lowercase()
                )))
            );
        }
    }

    #[test]
    fn a_windows_command_is_read_through_its_backslashes() {
        let relative = relative_command("./goose-package\\goose.exe").unwrap();
        assert_eq!(relative, Path::new("goose-package").join("goose.exe"));
        assert_eq!(command_key(&relative), "goose-package/goose.exe");
        assert_eq!(
            relative_command("./Applications/junie.app/Contents/MacOS/junie").unwrap(),
            ["Applications", "junie.app", "Contents", "MacOS", "junie"]
                .iter()
                .collect::<PathBuf>()
        );
        assert_eq!(
            relative_command("cursor-agent.cmd").unwrap(),
            Path::new("cursor-agent.cmd")
        );
        for refused in [
            "",
            ".",
            "/bin/sh",
            "\\evil.exe",
            "C:\\evil.exe",
            "../x",
            "a/../../x",
        ] {
            assert_eq!(relative_command(refused), None, "{refused}");
        }
    }

    struct Unpacked {
        _root: tempfile::TempDir,
        into: PathBuf,
        result: Result<PathBuf, UnpackFailure>,
    }

    fn unpacked(kind: ArchiveKind, bytes: &[u8], command: &str) -> Unpacked {
        let root = tempfile::tempdir().unwrap();
        let download = root.path().join("download");
        std::fs::write(&download, bytes).unwrap();
        let into = root.path().join("into");
        std::fs::create_dir(&into).unwrap();
        let result = unpack(kind, &download, &into, &relative_command(command).unwrap());
        Unpacked {
            _root: root,
            into,
            result,
        }
    }

    const PROGRAM: &[u8] = b"#!/bin/sh\necho acp\n";

    #[test]
    fn every_archive_format_unpacks_its_executable() {
        let items = [
            Item::Dir("pkg/"),
            Item::File("pkg/bin/tool", PROGRAM),
            Item::File("pkg/README", b"read me"),
        ];
        for (kind, bytes) in [
            (ArchiveKind::TarGz, fixtures::tar_gz(&items)),
            (ArchiveKind::TarBz2, fixtures::tar_bz2(&items)),
            (ArchiveKind::Zip, fixtures::zip(&items)),
        ] {
            let unpacked = unpacked(kind, &bytes, "./pkg/bin/tool");
            let command = unpacked
                .result
                .unwrap_or_else(|error| panic!("{kind:?}: {error}"));
            assert_eq!(command, unpacked.into.join("pkg").join("bin").join("tool"));
            assert_eq!(std::fs::read(&command).unwrap(), PROGRAM);
            assert_eq!(
                std::fs::read(unpacked.into.join("pkg").join("README")).unwrap(),
                b"read me"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::metadata(&command).unwrap().permissions().mode();
                assert_eq!(
                    mode & 0o111,
                    0o111,
                    "{kind:?} leaves its executable runnable"
                );
            }
        }
    }

    #[test]
    fn a_raw_executable_lands_where_its_command_names() {
        let unpacked = unpacked(ArchiveKind::Raw, PROGRAM, "./dist\\sigit.exe");
        let command = unpacked.result.unwrap();
        assert_eq!(command, unpacked.into.join("dist").join("sigit.exe"));
        assert_eq!(std::fs::read(command).unwrap(), PROGRAM);
    }

    #[test]
    fn an_entry_climbing_out_refuses_the_whole_archive() {
        for path in ["../escape", "pkg/../../escape", "/etc/escape"] {
            let items = [Item::File("pkg/tool", PROGRAM), Item::File(path, b"x")];
            for (kind, bytes) in [
                (ArchiveKind::TarGz, fixtures::tar_gz(&items)),
                (ArchiveKind::Zip, fixtures::zip(&items)),
            ] {
                let unpacked = unpacked(kind, &bytes, "pkg/tool");
                assert!(
                    matches!(unpacked.result, Err(UnpackFailure::Escapes(_))),
                    "{kind:?} {path}: {:?}",
                    unpacked.result
                );
                let outside = unpacked.into.parent().unwrap().join("escape");
                assert!(!outside.exists(), "{kind:?} {path} wrote outside");
            }
        }
    }

    #[test]
    fn a_link_leading_outside_refuses_the_whole_archive() {
        for target in ["../../outside", "/etc/passwd"] {
            let items = [
                Item::File("pkg/tool", PROGRAM),
                Item::Symlink("pkg/link", target),
            ];
            for (kind, bytes) in [
                (ArchiveKind::TarGz, fixtures::tar_gz(&items)),
                (ArchiveKind::Zip, fixtures::zip(&items)),
            ] {
                let unpacked = unpacked(kind, &bytes, "pkg/tool");
                assert!(
                    matches!(unpacked.result, Err(UnpackFailure::Escapes(_))),
                    "{kind:?} {target}: {:?}",
                    unpacked.result
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_staying_inside_unpacks_and_leads_to_its_executable() {
        let items = [
            Item::File("pkg/versions/1/tool", PROGRAM),
            Item::Symlink("pkg/current", "versions/1"),
        ];
        for (kind, bytes) in [
            (ArchiveKind::TarGz, fixtures::tar_gz(&items)),
            (ArchiveKind::Zip, fixtures::zip(&items)),
        ] {
            let unpacked = unpacked(kind, &bytes, "pkg/current/tool");
            assert!(unpacked.result.is_ok(), "{kind:?}: {:?}", unpacked.result);
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_executable_reached_through_a_link_leading_outside_is_refused() {
        // A link within the archive's rules may still lead, once unpacked, nowhere it may.
        let root = tempfile::tempdir().unwrap();
        let into = root.path().join("into");
        std::fs::create_dir(&into).unwrap();
        std::fs::write(root.path().join("outside"), PROGRAM).unwrap();
        std::os::unix::fs::symlink(root.path().join("outside"), into.join("tool")).unwrap();
        assert_eq!(
            super::locate_command(&into, Path::new("tool")),
            Err(UnpackFailure::CommandEscapes("tool".to_owned()))
        );
    }

    #[test]
    fn an_archive_without_its_executable_is_refused() {
        let bytes = fixtures::tar_gz(&[Item::File("pkg/other", PROGRAM)]);
        let unpacked = unpacked(ArchiveKind::TarGz, &bytes, "pkg/tool");
        assert_eq!(
            unpacked.result,
            Err(UnpackFailure::MissingCommand("pkg/tool".to_owned()))
        );
    }

    #[test]
    fn a_corrupt_archive_is_refused() {
        let zip = unpacked(ArchiveKind::Zip, b"not a zip", "tool");
        assert!(matches!(zip.result, Err(UnpackFailure::Unreadable(_))));
        let tar = unpacked(ArchiveKind::TarGz, b"not gzip", "tool");
        assert!(matches!(tar.result, Err(UnpackFailure::Unreadable(_))));
    }
}
