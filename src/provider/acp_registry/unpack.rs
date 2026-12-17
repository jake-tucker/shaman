//! Unpacking what a `binary` install from the ACP Registry downloads, in pure Rust: a
//! `.tar.gz` or `.tgz`, a `.tar.bz2` or `.tbz2`, a `.zip`, or the executable itself. An
//! installer package — `.dmg`, `.pkg`, `.deb`, `.rpm`, `.msi`, `.appimage` — is refused, since
//! installing one would run the platform's installer rather than unpack a program Shaman
//! launches, and so is an archive in any other format, rather than being taken for an
//! executable.
//!
//! Nothing an archive holds may land outside the directory it is unpacked into:
//! - an entry naming an absolute path or climbing out with `..` refuses the whole archive, and
//!   so does one with a part no platform could hold within it: a drive or stream (`C:`, `a:b`),
//!   a `\`, which Windows reads as a separator, or, on Windows, a device (`CON`, `com1.txt`) or
//!   a name ending in `.` or a space, which Windows writes under another name;
//! - nothing is ever written through a link, nor over one: an entry whose path passes through a
//!   link already unpacked, or ends on one, refuses the whole archive;
//! - a link's target may climb no higher than the directory holding it, and only before it
//!   descends: `../../lib/x` beneath `a/b/` is taken, `x/../..` is not.
//!
//! Since no entry is written through a link, every directory a link is unpacked into is a real
//! one, so a target climbing no higher than its depth stays inside; and since every link stays
//! inside, a target descending through another link does too.
//!
//! Windows makes a link only for a user allowed to, so no link is made there, but neither is
//! an archive holding one refused: archives published for Windows hold some, as a Python
//! environment's `lib64 -> lib`, beside an executable that needs none of them. A link is checked
//! as on any platform and where it would be is remembered, compared without regard to case as
//! Windows compares names, so an archive is refused on Windows where it is refused elsewhere:
//! written through or over where a link would be. An executable reached through a link is not
//! found there, and a link unpacked over a file unpacked before it takes the file away, as it
//! does elsewhere, but leaves nothing in its place.
//!
//! Unpacking is bounded: by how many bytes it writes, how many entries it holds, and when it
//! must be done, so an archive that expands without end refuses itself rather than filling the
//! disk. The executable an entry names is found within the directory once everything is
//! unpacked, through any links inside it, and refused where it leads outside.

use std::{
    cell::RefCell,
    collections::HashSet,
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

use reqwest::Url;

/// What a download is, as the path of the URL it came from says.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ArchiveKind {
    TarGz,
    TarBz2,
    Zip,
    /// The executable itself: an `.exe`, or a name with no archive's extension.
    Raw,
}

/// The installer packages a `binary` install refuses.
const INSTALLER_EXTENSIONS: [&str; 6] = [".dmg", ".pkg", ".deb", ".rpm", ".msi", ".appimage"];

/// The archives and compressed files Shaman cannot unpack, refused rather than taken for an
/// executable.
const UNSUPPORTED_EXTENSIONS: [&str; 16] = [
    ".tar.xz", ".txz", ".xz", ".tar.zst", ".tzst", ".zst", ".tar.lz", ".lz", ".lzma", ".lz4",
    ".7z", ".rar", ".cab", ".tar", ".gz", ".bz2",
];

/// The most bytes a link's target may be within a `.zip`.
const MOST_LINK_TARGET_BYTES: u64 = 4096;

/// How much is copied between looks at the bounds.
const CHUNK_BYTES: usize = 64 * 1024;

/// Why what was downloaded could not be unpacked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UnpackFailure {
    /// It is an installer package, named by its extension.
    Installer(String),
    /// It is an archive in a format Shaman does not unpack, named by its extension.
    UnsupportedArchive(String),
    /// An entry, named, would land outside the directory it is unpacked into, or be written
    /// through or over a link.
    Escapes(String),
    /// The archive could not be read.
    Unreadable(String),
    /// It expands past this many bytes.
    TooLarge(u64),
    /// It holds more than this many entries.
    TooManyEntries(u64),
    /// It took longer to unpack than unpacking may.
    TimedOut,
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
                "the ACP registry offers it as a {extension} installer, which Shaman does not run"
            ),
            Self::UnsupportedArchive(extension) => write!(
                formatter,
                "the ACP registry offers it as a {extension} archive, which Shaman cannot unpack"
            ),
            Self::Escapes(entry) => write!(
                formatter,
                "its archive holds `{entry}`, which would land outside where it is installed"
            ),
            Self::Unreadable(why) => write!(formatter, "its archive could not be read: {why}"),
            Self::TooLarge(most) => {
                write!(
                    formatter,
                    "its archive expands past {most} bytes, more than Shaman unpacks"
                )
            }
            Self::TooManyEntries(most) => {
                write!(
                    formatter,
                    "its archive holds more than {most} files, more than Shaman unpacks"
                )
            }
            Self::TimedOut => formatter.write_str("its archive took too long to unpack"),
            Self::MissingCommand(command) => {
                write!(formatter, "its archive holds no `{command}` to launch")
            }
            Self::CommandEscapes(command) => write!(
                formatter,
                "`{command}` in its archive leads outside where it is installed"
            ),
            Self::MalformedCommand(command) => write!(
                formatter,
                "the ACP registry names `{command}` to launch, which is no path within its archive"
            ),
            Self::Io(why) => write!(formatter, "it could not be unpacked: {why}"),
        }
    }
}

fn io_failure(error: io::Error) -> UnpackFailure {
    UnpackFailure::Io(error.to_string())
}

/// How far one unpacking may go.
#[derive(Clone, Copy, Debug)]
pub(crate) struct UnpackBounds {
    /// The most bytes it may write, across every file.
    pub(crate) most_bytes: u64,
    /// The most entries the archive may hold.
    pub(crate) most_entries: u64,
    /// How long it may take.
    pub(crate) timeout: Duration,
}

/// What an unpacking has left of its bounds.
struct Budget {
    bounds: UnpackBounds,
    bytes: u64,
    entries: u64,
    deadline: Instant,
}

impl Budget {
    fn new(bounds: UnpackBounds) -> Self {
        Self {
            bounds,
            bytes: 0,
            entries: 0,
            deadline: Instant::now() + bounds.timeout,
        }
    }

    fn in_time(&self) -> Result<(), UnpackFailure> {
        if Instant::now() > self.deadline {
            Err(UnpackFailure::TimedOut)
        } else {
            Ok(())
        }
    }

    /// Counts one more entry.
    fn entry(&mut self) -> Result<(), UnpackFailure> {
        self.entries += 1;
        if self.entries > self.bounds.most_entries {
            return Err(UnpackFailure::TooManyEntries(self.bounds.most_entries));
        }
        self.in_time()
    }

    /// Copies `reader` into `writer`, counting every byte against the bounds.
    fn copy(
        &mut self,
        reader: &mut dyn Read,
        writer: &mut dyn io::Write,
    ) -> Result<(), UnpackFailure> {
        let mut chunk = vec![0; CHUNK_BYTES];
        loop {
            let read = match reader.read(&mut chunk) {
                Ok(0) => return Ok(()),
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(UnpackFailure::Unreadable(error.to_string())),
            };
            self.bytes += read as u64;
            if self.bytes > self.bounds.most_bytes {
                return Err(UnpackFailure::TooLarge(self.bounds.most_bytes));
            }
            writer.write_all(&chunk[..read]).map_err(io_failure)?;
            self.in_time()?;
        }
    }
}

/// What `url` downloads, as the last segment of its path says, its query and fragment aside.
pub(crate) fn archive_kind(url: &Url) -> Result<ArchiveKind, UnpackFailure> {
    let name = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let ending = |extensions: &[&str]| {
        extensions
            .iter()
            .find(|extension| name.ends_with(*extension))
            .map(|extension| (*extension).to_owned())
    };
    if let Some(extension) = ending(&INSTALLER_EXTENSIONS) {
        return Err(UnpackFailure::Installer(extension));
    }
    if ending(&[".tar.gz", ".tgz"]).is_some() {
        return Ok(ArchiveKind::TarGz);
    }
    if ending(&[".tar.bz2", ".tbz2"]).is_some() {
        return Ok(ArchiveKind::TarBz2);
    }
    if ending(&[".zip"]).is_some() {
        return Ok(ArchiveKind::Zip);
    }
    if let Some(extension) = ending(&UNSUPPORTED_EXTENSIONS) {
        return Err(UnpackFailure::UnsupportedArchive(extension));
    }
    Ok(ArchiveKind::Raw)
}

/// The executable an ACP Registry entry's `cmd` names, as a path relative to where it is
/// unpacked: separated by `/` or by `\` alike, since an entry for Windows may name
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
            part if !names_a_file(part, cfg!(windows)) => return None,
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
/// every `.` dropped; `None` where it is absolute, climbs out with `..`, or holds a part that
/// [`names_a_file`] refuses. A part naming a drive would otherwise take the place of all before
/// it on Windows: `pkg/C:/x` pushed part by part is `C:x`, beneath the Server's own directory on
/// that drive.
fn contained(path: &Path) -> Option<PathBuf> {
    let mut inside = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) if names_a_file(&part.to_string_lossy(), cfg!(windows)) => {
                inside.push(part);
            }
            Component::CurDir => {}
            Component::Normal(_)
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => return None,
        }
    }
    Some(inside)
}

/// Whether `part`, one name within a path, names a file in the directory holding it, on Windows
/// where `windows` says so: never a drive or a stream (`:`), a `\`, which Windows reads as a
/// separator, or a NUL; and on Windows never a device, nor a name ending in `.` or a space,
/// which Windows writes as the name without them.
fn names_a_file(part: &str, windows: bool) -> bool {
    if part.is_empty() || part.contains([':', '\\', '\0']) {
        return false;
    }
    if !windows {
        return true;
    }
    if part.ends_with(['.', ' ']) {
        return false;
    }
    let stem = part.split('.').next().unwrap_or(part).trim_end_matches(' ');
    !is_windows_device(stem)
}

/// Whether Windows takes `stem`, a name with its extensions dropped, for a device in every
/// directory: `CON`, `PRN`, `AUX`, `NUL`, `COM0` to `COM9` and `LPT0` to `LPT9`, superscript
/// digits included, in any case.
fn is_windows_device(stem: &str) -> bool {
    let stem = stem.to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let Some(number) = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
    else {
        return false;
    };
    matches!(number, "¹" | "²" | "³")
        || (number.len() == 1 && number.bytes().all(|digit| digit.is_ascii_digit()))
}

/// Whether a link at `entry`, a path within the directory unpacked into, may lead to
/// `target`: relative, separated by `/` alone, climbing with `..` only before it descends and
/// no higher than the directory holding the link.
fn link_target_stays_inside(entry: &Path, target: &str) -> bool {
    if target.is_empty() || target.starts_with('/') || target.contains(['\\', ':', '\0']) {
        return false;
    }
    let depth = entry
        .parent()
        .map_or(0, |parent| parent.components().count());
    let mut climbs = 0;
    let mut descended = false;
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." if descended => return false,
            ".." => climbs += 1,
            _ => descended = true,
        }
    }
    climbs <= depth
}

/// `inside`, a path within the directory unpacked into, as [`Tree`] remembers a link at it:
/// lowercase on Windows, which names `lib64` and `LIB64` alike.
fn link_spot(inside: &Path) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(inside.to_string_lossy().to_lowercase())
    } else {
        inside.to_owned()
    }
}

/// The directory an archive is unpacked into, written so nothing passes through a link.
struct Tree<'a> {
    root: &'a Path,
    /// Every path within `root` a link was unpacked at, including those Windows makes no link
    /// at, refused as the link itself would be; each as [`link_spot`] spells it.
    links: RefCell<HashSet<PathBuf>>,
}

impl<'a> Tree<'a> {
    fn new(root: &'a Path) -> Self {
        Self {
            root,
            links: RefCell::default(),
        }
    }

    /// Whether a link was unpacked at `inside`, a path within the root.
    fn is_link(&self, inside: &Path) -> bool {
        self.links.borrow().contains(&link_spot(inside))
    }

    /// Makes `inside` and every directory above it, refusing any that is a link or a file.
    fn directories(&self, inside: &Path, named: &str) -> Result<(), UnpackFailure> {
        let mut at = self.root.to_owned();
        let mut within = PathBuf::new();
        for component in inside.components() {
            at.push(component);
            within.push(component);
            if self.is_link(&within) {
                return Err(UnpackFailure::Escapes(named.to_owned()));
            }
            match fs::symlink_metadata(&at) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(UnpackFailure::Escapes(named.to_owned()));
                }
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => {
                    return Err(UnpackFailure::Unreadable(format!(
                        "`{named}` lies beneath a file"
                    )));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir(&at).map_err(io_failure)?;
                }
                Err(error) => return Err(io_failure(error)),
            }
        }
        Ok(())
    }

    /// Where `inside` is written, every directory above it made: refused where something is
    /// there already but a file, which is taken away.
    fn place(&self, inside: &Path, named: &str) -> Result<PathBuf, UnpackFailure> {
        if let Some(parent) = inside.parent() {
            self.directories(parent, named)?;
        }
        if self.is_link(inside) {
            return Err(UnpackFailure::Escapes(named.to_owned()));
        }
        let placed = self.root.join(inside);
        match fs::symlink_metadata(&placed) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                Err(UnpackFailure::Escapes(named.to_owned()))
            }
            Ok(metadata) if metadata.is_dir() => Err(UnpackFailure::Unreadable(format!(
                "`{named}` is both a directory and a file"
            ))),
            Ok(_) => {
                fs::remove_file(&placed).map_err(io_failure)?;
                Ok(placed)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(placed),
            Err(error) => Err(io_failure(error)),
        }
    }

    fn file(
        &self,
        inside: &Path,
        named: &str,
        contents: &mut dyn Read,
        mode: Option<u32>,
        budget: &mut Budget,
    ) -> Result<(), UnpackFailure> {
        let placed = self.place(inside, named)?;
        // Made afresh, so not even a link raced in its place is followed.
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&placed)
            .map_err(io_failure)?;
        budget.copy(contents, &mut file)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // No file comes out writable by anyone but its owner, nor set-user-ID.
            let mode = mode.unwrap_or(0o644) & 0o755;
            file.set_permissions(fs::Permissions::from_mode(mode))
                .map_err(io_failure)?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        Ok(())
    }

    fn symlink(&self, inside: &Path, target: &str, named: &str) -> Result<(), UnpackFailure> {
        if !link_target_stays_inside(inside, target) {
            return Err(UnpackFailure::Escapes(named.to_owned()));
        }
        // A file unpacked here before is taken away.
        let placed = self.place(inside, named)?;
        // Windows makes a link only for a user allowed to, so none is made there, and nothing
        // stands in place of a file taken away; where the link would be is remembered all the
        // same, as the module's docs say.
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, &placed).map_err(io_failure)?;
        #[cfg(not(unix))]
        let _ = placed;
        self.links.borrow_mut().insert(link_spot(inside));
        Ok(())
    }

    /// A hard link, unpacked as a copy of the file it links to, which must already be
    /// unpacked and reached through no link.
    fn hard_link(
        &self,
        inside: &Path,
        target: &Path,
        named: &str,
        budget: &mut Budget,
    ) -> Result<(), UnpackFailure> {
        let source = contained(target).ok_or_else(|| UnpackFailure::Escapes(named.to_owned()))?;
        let mut at = self.root.to_owned();
        let mut within = PathBuf::new();
        for component in source.components() {
            at.push(component);
            within.push(component);
            if self.is_link(&within) {
                return Err(UnpackFailure::Escapes(named.to_owned()));
            }
            let metadata = fs::symlink_metadata(&at).map_err(|_| {
                UnpackFailure::Unreadable(format!("`{named}` links to nothing unpacked before it"))
            })?;
            if metadata.file_type().is_symlink() {
                return Err(UnpackFailure::Escapes(named.to_owned()));
            }
        }
        if !fs::symlink_metadata(&at).is_ok_and(|metadata| metadata.is_file()) {
            return Err(UnpackFailure::Unreadable(format!(
                "`{named}` links to no file"
            )));
        }
        let mode = file_mode(&at);
        let mut source = fs::File::open(&at).map_err(io_failure)?;
        self.file(inside, named, &mut source, mode, budget)
    }
}

#[cfg(unix)]
fn file_mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path)
        .ok()
        .map(|metadata| metadata.permissions().mode())
}

#[cfg(not(unix))]
fn file_mode(_path: &Path) -> Option<u32> {
    None
}

/// Unpacks `download`, a file of `kind`, into `into`, a directory of its own that exists and
/// holds nothing, within `bounds`, then finds the executable `command` names within it and
/// makes it executable. Answers where that executable is.
pub(crate) fn unpack(
    kind: ArchiveKind,
    download: &Path,
    into: &Path,
    command: &Path,
    bounds: UnpackBounds,
) -> Result<PathBuf, UnpackFailure> {
    let tree = Tree::new(into);
    let mut budget = Budget::new(bounds);
    let open = || {
        fs::File::open(download)
            .map(io::BufReader::new)
            .map_err(io_failure)
    };
    match kind {
        ArchiveKind::TarGz => {
            unpack_tar(flate2::read::GzDecoder::new(open()?), &tree, &mut budget)?
        }
        ArchiveKind::TarBz2 => {
            unpack_tar(bzip2::read::BzDecoder::new(open()?), &tree, &mut budget)?;
        }
        ArchiveKind::Zip => unpack_zip(open()?, &tree, &mut budget)?,
        ArchiveKind::Raw => {
            let named = command_key(command);
            budget.entry()?;
            tree.file(command, &named, &mut open()?, Some(0o755), &mut budget)?;
        }
    }
    locate_command(into, command)
}

fn unpack_tar(
    reader: impl Read,
    tree: &Tree<'_>,
    budget: &mut Budget,
) -> Result<(), UnpackFailure> {
    let unreadable = |error: io::Error| UnpackFailure::Unreadable(error.to_string());
    let mut archive = tar::Archive::new(reader);
    for entry in archive.entries().map_err(unreadable)? {
        budget.entry()?;
        let mut entry = entry.map_err(unreadable)?;
        let path = entry.path().map_err(unreadable)?.into_owned();
        let named = path.to_string_lossy().into_owned();
        let Some(inside) = contained(&path) else {
            return Err(UnpackFailure::Escapes(named));
        };
        if inside.as_os_str().is_empty() {
            continue;
        }
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            tree.directories(&inside, &named)?;
        } else if kind.is_file() || kind.is_contiguous() {
            let mode = entry.header().mode().ok();
            tree.file(&inside, &named, &mut entry, mode, budget)?;
        } else if kind.is_symlink() || kind.is_hard_link() {
            let target = entry
                .link_name()
                .map_err(unreadable)?
                .ok_or_else(|| UnpackFailure::Unreadable(format!("`{named}` links nowhere")))?
                .into_owned();
            if kind.is_symlink() {
                let target = target
                    .to_str()
                    .ok_or_else(|| UnpackFailure::Escapes(named.clone()))?;
                tree.symlink(&inside, target, &named)?;
            } else {
                tree.hard_link(&inside, &target, &named, budget)?;
            }
        } else if kind.is_gnu_sparse() {
            return Err(UnpackFailure::Unreadable(format!(
                "`{named}` is a sparse file, which Shaman does not unpack"
            )));
        }
        // Anything else — a device, a FIFO, a header of the archive's own — unpacks nothing.
    }
    Ok(())
}

fn unpack_zip(
    reader: impl Read + io::Seek,
    tree: &Tree<'_>,
    budget: &mut Budget,
) -> Result<(), UnpackFailure> {
    let unreadable = |error: zip::result::ZipError| UnpackFailure::Unreadable(error.to_string());
    let mut archive = zip::ZipArchive::new(reader).map_err(unreadable)?;
    for index in 0..archive.len() {
        budget.entry()?;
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
        if entry.is_dir() {
            tree.directories(&inside, &named)?;
        } else if entry.is_symlink() {
            let mut target = String::new();
            (&mut entry)
                .take(MOST_LINK_TARGET_BYTES)
                .read_to_string(&mut target)
                .map_err(|error| UnpackFailure::Unreadable(error.to_string()))?;
            tree.symlink(&inside, &target, &named)?;
        } else {
            let mode = entry.unix_mode();
            tree.file(&inside, &named, &mut entry, mode, budget)?;
        }
    }
    Ok(())
}

/// Validates every entry of a `.zip` archive against path containment, link
/// containment, entry count, and declared uncompressed size bounds without
/// writing to disk. Used before delegating extraction to macOS `ditto`.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn validate_zip(download: &Path, bounds: UnpackBounds) -> Result<(), UnpackFailure> {
    let file = fs::File::open(download).map_err(io_failure)?;
    let unreadable = |error: zip::result::ZipError| UnpackFailure::Unreadable(error.to_string());
    let mut archive = zip::ZipArchive::new(io::BufReader::new(file)).map_err(unreadable)?;
    let mut budget = Budget::new(bounds);
    let mut symlink_spots: HashSet<PathBuf> = HashSet::new();
    let mut total_uncompressed = 0u64;

    for index in 0..archive.len() {
        budget.entry()?;
        let mut entry = archive.by_index(index).map_err(unreadable)?;
        let named = entry.name_raw().escape_ascii().to_string();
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

        let mut prefix = PathBuf::new();
        for component in inside.components() {
            prefix.push(component);
            if symlink_spots.contains(&link_spot(&prefix)) {
                return Err(UnpackFailure::Escapes(named));
            }
        }

        if entry.is_symlink() {
            let mut target = String::new();
            (&mut entry)
                .take(MOST_LINK_TARGET_BYTES + 1)
                .read_to_string(&mut target)
                .map_err(|error| UnpackFailure::Unreadable(error.to_string()))?;
            if target.len() as u64 > MOST_LINK_TARGET_BYTES
                || !link_target_stays_inside(&inside, &target)
            {
                return Err(UnpackFailure::Escapes(named));
            }
            symlink_spots.insert(link_spot(&inside));
        } else if !entry.is_dir() {
            total_uncompressed = total_uncompressed.saturating_add(entry.size());
            if total_uncompressed > bounds.most_bytes {
                return Err(UnpackFailure::TooLarge(bounds.most_bytes));
            }
        }
    }
    Ok(())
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
    //! Archives built in memory, as an ACP Registry entry's download would be.

    use std::io::Write as _;

    /// One entry of an archive built for a test.
    pub(crate) enum Item<'a> {
        File(&'a str, &'a [u8]),
        Dir(&'a str),
        Symlink(&'a str, &'a str),
        HardLink(&'a str, &'a str),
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
                Item::Symlink(path, target) | Item::HardLink(path, target) => {
                    header.set_entry_type(if matches!(item, Item::Symlink(..)) {
                        tar::EntryType::Symlink
                    } else {
                        tar::EntryType::Link
                    });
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
                Item::HardLink(..) => panic!("a zip holds no hard link"),
            }
        }
        writer.finish().unwrap().into_inner()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::{Path, PathBuf},
        time::Duration,
    };

    use reqwest::Url;

    use super::{
        ArchiveKind, UnpackBounds, UnpackFailure, archive_kind, command_key, fixtures,
        fixtures::Item, link_target_stays_inside, names_a_file, relative_command, unpack,
    };

    const BOUNDS: UnpackBounds = UnpackBounds {
        most_bytes: 64 * 1024 * 1024,
        most_entries: 1000,
        timeout: Duration::from_secs(30),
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
        for (url, extension) in [
            ("https://x.test/a.tar.xz", ".tar.xz"),
            ("https://x.test/a.7z", ".7z"),
            ("https://x.test/a.tar.zst", ".tar.zst"),
            ("https://x.test/a.tar", ".tar"),
            ("https://x.test/a.gz", ".gz"),
        ] {
            assert_eq!(
                kind(url),
                Err(UnpackFailure::UnsupportedArchive(extension.to_owned())),
                "{url}"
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

    #[test]
    fn a_link_may_climb_no_higher_than_its_directory_and_only_before_descending() {
        let entry = Path::new("a").join("b").join("link");
        for (target, stays) in [
            ("x", true),
            ("./x/y", true),
            ("../x", true),
            ("../../lib/x", true),
            ("..", true),
            ("../../..", false),
            ("x/../..", false),
            ("x/../y", false),
            ("/etc/passwd", false),
            ("..\\x", false),
            ("C:x", false),
            ("", false),
        ] {
            assert_eq!(link_target_stays_inside(&entry, target), stays, "{target}");
        }
        assert!(!link_target_stays_inside(Path::new("top"), ".."));
    }

    struct Unpacked {
        root: tempfile::TempDir,
        into: PathBuf,
        result: Result<PathBuf, UnpackFailure>,
    }

    impl Unpacked {
        /// Whether anything was written beside the directory unpacked into.
        fn wrote_outside(&self) -> bool {
            std::fs::read_dir(self.root.path()).unwrap().any(|entry| {
                !["download", "into"].contains(&entry.unwrap().file_name().to_str().unwrap())
            })
        }
    }

    fn unpacked_within(
        kind: ArchiveKind,
        bytes: &[u8],
        command: &str,
        bounds: UnpackBounds,
    ) -> Unpacked {
        let root = tempfile::tempdir().unwrap();
        let download = root.path().join("download");
        std::fs::write(&download, bytes).unwrap();
        let into = root.path().join("into");
        std::fs::create_dir(&into).unwrap();
        let result = unpack(
            kind,
            &download,
            &into,
            &relative_command(command).unwrap(),
            bounds,
        );
        Unpacked { root, into, result }
    }

    fn unpacked(kind: ArchiveKind, bytes: &[u8], command: &str) -> Unpacked {
        unpacked_within(kind, bytes, command, BOUNDS)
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
                .clone()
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
    fn a_hard_link_unpacks_as_a_copy_of_what_it_links_to() {
        let bytes = fixtures::tar_gz(&[
            Item::File("pkg/real", PROGRAM),
            Item::HardLink("pkg/tool", "pkg/real"),
        ]);
        let copied = unpacked(ArchiveKind::TarGz, &bytes, "pkg/tool");
        assert_eq!(std::fs::read(copied.result.unwrap()).unwrap(), PROGRAM);
        let escaping = fixtures::tar_gz(&[
            Item::File("pkg/tool", PROGRAM),
            Item::HardLink("pkg/other", "../outside"),
        ]);
        let unpacked = unpacked(ArchiveKind::TarGz, &escaping, "pkg/tool");
        assert!(matches!(unpacked.result, Err(UnpackFailure::Escapes(_))));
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
                assert!(!unpacked.wrote_outside(), "{kind:?} {path} wrote outside");
            }
        }
    }

    /// A part naming a drive would take the place of everything before it on Windows, so
    /// `pkg/C:/x` would land beneath the Server's own directory on that drive.
    #[test]
    fn an_entry_with_a_part_naming_no_file_refuses_the_whole_archive() {
        for path in [
            "pkg/C:/x",
            "pkg/C:",
            "pkg/a:b",
            "pkg/C:x",
            "pkg\\..\\..\\escape",
        ] {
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
                assert!(!unpacked.wrote_outside(), "{kind:?} {path} wrote outside");
            }
        }
        let copied = [
            Item::File("pkg/tool", PROGRAM),
            Item::HardLink("pkg/copy", "pkg/C:/tool"),
        ];
        let unpacked = unpacked(ArchiveKind::TarGz, &fixtures::tar_gz(&copied), "pkg/tool");
        assert!(
            matches!(unpacked.result, Err(UnpackFailure::Escapes(_))),
            "{:?}",
            unpacked.result
        );
        assert_eq!(relative_command("pkg/C:/tool"), None);
    }

    #[test]
    fn a_part_names_a_file_unless_some_platform_would_read_it_otherwise() {
        for windows in [false, true] {
            for part in [
                "tool", "tool.exe", "lib64", ".hidden", "CONSOLE", "com10", "lpt",
            ] {
                assert!(names_a_file(part, windows), "{part} on Windows: {windows}");
            }
            for part in ["", "C:", "a:b", "a\\b", "\\", "a\0b"] {
                assert!(!names_a_file(part, windows), "{part} on Windows: {windows}");
            }
        }
        // What Windows reads as a device, or writes under another name, is a file elsewhere.
        for part in [
            "CON",
            "con",
            "con.txt",
            "NUL.tar.gz",
            "aux ",
            "prn",
            "COM1",
            "com9.log",
            "LPT0",
            "COM\u{b9}",
            "conin$",
            "tool.",
            "tool ",
            "...",
        ] {
            assert!(names_a_file(part, false), "{part} off Windows");
            assert!(!names_a_file(part, true), "{part} on Windows");
        }
    }

    #[cfg(windows)]
    #[test]
    fn an_entry_windows_would_read_as_a_device_or_another_name_refuses_the_whole_archive() {
        for path in [
            "pkg/CON",
            "pkg/aux.txt",
            "pkg/com1/x",
            "pkg/tool.",
            "pkg/tool ",
        ] {
            let items = [Item::File("pkg/tool.exe", PROGRAM), Item::File(path, b"x")];
            for (kind, bytes) in [
                (ArchiveKind::TarGz, fixtures::tar_gz(&items)),
                (ArchiveKind::Zip, fixtures::zip(&items)),
            ] {
                let unpacked = unpacked(kind, &bytes, "pkg/tool.exe");
                assert!(
                    matches!(unpacked.result, Err(UnpackFailure::Escapes(_))),
                    "{kind:?} {path}: {:?}",
                    unpacked.result
                );
            }
        }
    }

    /// Windows names `lib64` and `LIB64` alike, so where a link would be is too.
    #[cfg(windows)]
    #[test]
    fn nothing_is_written_through_a_link_spelled_in_another_case_on_windows() {
        let items = [
            Item::File("pkg/tool.exe", PROGRAM),
            Item::Symlink("pkg/lib64", "lib"),
            Item::File("pkg/LIB64/x", b"x"),
        ];
        for (kind, bytes) in [
            (ArchiveKind::TarGz, fixtures::tar_gz(&items)),
            (ArchiveKind::Zip, fixtures::zip(&items)),
        ] {
            let unpacked = unpacked(kind, &bytes, "pkg/tool.exe");
            assert!(
                matches!(unpacked.result, Err(UnpackFailure::Escapes(_))),
                "{kind:?}: {:?}",
                unpacked.result
            );
        }
    }

    #[test]
    fn a_link_leading_outside_refuses_the_whole_archive() {
        for target in ["../../outside", "/etc/passwd", "x/../.."] {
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

    /// The chain a review found: a link to its own parent, a link written through it, and a
    /// file written through that, which a lexical check alone would let land two levels up.
    #[test]
    fn a_chain_of_links_never_writes_outside() {
        let items = [
            Item::Symlink("d/l", ".."),
            Item::Symlink("d/l/d/l/up", "../.."),
            Item::Symlink("f", "up/victim.txt"),
            Item::File("d/l/f", b"pwned"),
            Item::File("tool", PROGRAM),
        ];
        for (kind, bytes) in [
            (ArchiveKind::TarGz, fixtures::tar_gz(&items)),
            (ArchiveKind::Zip, fixtures::zip(&items)),
        ] {
            let unpacked = unpacked(kind, &bytes, "tool");
            assert!(
                matches!(unpacked.result, Err(UnpackFailure::Escapes(_))),
                "{kind:?}: {:?}",
                unpacked.result
            );
            assert!(!unpacked.wrote_outside(), "{kind:?} wrote outside");
            let above = unpacked.root.path().parent().unwrap().join("victim.txt");
            assert!(!above.exists(), "{kind:?} wrote two levels up");
        }
    }

    #[test]
    fn nothing_is_written_over_a_link() {
        // A link inside, then a file of the same name, which would follow it. A zip holds no
        // two entries of one name, so only a tar can try it.
        let items = [
            Item::File("tool", PROGRAM),
            Item::Symlink("alias", "tool"),
            Item::File("alias", b"overwritten"),
        ];
        let unpacked = unpacked(ArchiveKind::TarGz, &fixtures::tar_gz(&items), "tool");
        assert!(
            matches!(unpacked.result, Err(UnpackFailure::Escapes(_))),
            "{:?}",
            unpacked.result
        );
        assert_eq!(std::fs::read(unpacked.into.join("tool")).unwrap(), PROGRAM);
    }

    #[test]
    fn nothing_is_copied_through_a_link() {
        let items = [
            Item::File("pkg/real/tool", PROGRAM),
            Item::Symlink("pkg/alias", "real"),
            Item::HardLink("pkg/tool", "pkg/alias/tool"),
        ];
        let unpacked = unpacked(ArchiveKind::TarGz, &fixtures::tar_gz(&items), "pkg/tool");
        assert!(
            matches!(unpacked.result, Err(UnpackFailure::Escapes(_))),
            "{:?}",
            unpacked.result
        );
    }

    /// Windows makes no link, but unpacks what else the archive holds.
    #[cfg(windows)]
    #[test]
    fn a_link_staying_inside_is_not_made_on_windows() {
        let items = [
            Item::File("pkg/tool.exe", PROGRAM),
            Item::Symlink("pkg/lib64", "lib"),
        ];
        for (kind, bytes) in [
            (ArchiveKind::TarGz, fixtures::tar_gz(&items)),
            (ArchiveKind::Zip, fixtures::zip(&items)),
        ] {
            let unpacked = unpacked(kind, &bytes, "pkg/tool.exe");
            assert!(unpacked.result.is_ok(), "{kind:?}: {:?}", unpacked.result);
            let link = unpacked.into.join("pkg").join("lib64");
            assert!(
                std::fs::symlink_metadata(&link).is_err(),
                "{kind:?} made a link"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_staying_inside_unpacks_and_leads_to_its_executable() {
        let items = [
            Item::File("pkg/versions/1/tool", PROGRAM),
            Item::Symlink("pkg/current", "versions/1"),
            Item::Symlink("pkg/bin/tool", "../current/tool"),
        ];
        for (kind, bytes) in [
            (ArchiveKind::TarGz, fixtures::tar_gz(&items)),
            (ArchiveKind::Zip, fixtures::zip(&items)),
        ] {
            let unpacked = unpacked(kind, &bytes, "pkg/bin/tool");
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
    fn an_archive_expanding_past_its_bounds_is_refused() {
        // A few kilobytes that expand to eight megabytes.
        let zeros = vec![0_u8; 8 * 1024 * 1024];
        let items = [Item::File("tool", PROGRAM), Item::File("bomb", &zeros)];
        let small = UnpackBounds {
            most_bytes: 1024 * 1024,
            ..BOUNDS
        };
        for (kind, bytes) in [
            (ArchiveKind::TarGz, fixtures::tar_gz(&items)),
            (ArchiveKind::TarBz2, fixtures::tar_bz2(&items)),
            (ArchiveKind::Zip, fixtures::zip(&items)),
        ] {
            assert!(bytes.len() < 128 * 1024, "{kind:?} compresses the bomb");
            let unpacked = unpacked_within(kind, &bytes, "tool", small);
            assert_eq!(
                unpacked.result,
                Err(UnpackFailure::TooLarge(1024 * 1024)),
                "{kind:?}"
            );
        }

        let many = (0..20).map(|index| format!("f{index}")).collect::<Vec<_>>();
        let items = many
            .iter()
            .map(|name| Item::File(name, b"x"))
            .collect::<Vec<_>>();
        let few = UnpackBounds {
            most_entries: 10,
            ..BOUNDS
        };
        let unpacked = unpacked_within(ArchiveKind::Zip, &fixtures::zip(&items), "f0", few);
        assert_eq!(unpacked.result, Err(UnpackFailure::TooManyEntries(10)));

        let none = UnpackBounds {
            timeout: Duration::ZERO,
            ..BOUNDS
        };
        let unpacked = unpacked_within(ArchiveKind::Zip, &fixtures::zip(&items), "f0", none);
        assert_eq!(unpacked.result, Err(UnpackFailure::TimedOut));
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

    #[test]
    fn validate_zip_accepts_contained_archives_and_refuses_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.zip");
        std::fs::write(&good, fixtures::zip(&[Item::File("pkg/bin", PROGRAM)])).unwrap();
        assert_eq!(super::validate_zip(&good, BOUNDS), Ok(()));

        let escape = dir.path().join("escape.zip");
        std::fs::write(&escape, fixtures::zip(&[Item::File("../outside", PROGRAM)])).unwrap();
        assert!(matches!(
            super::validate_zip(&escape, BOUNDS),
            Err(UnpackFailure::Escapes(_))
        ));

        let symlink_escape = dir.path().join("symlink.zip");
        std::fs::write(
            &symlink_escape,
            fixtures::zip(&[Item::Symlink("pkg/link", "../../outside")]),
        )
        .unwrap();
        assert!(matches!(
            super::validate_zip(&symlink_escape, BOUNDS),
            Err(UnpackFailure::Escapes(_))
        ));
    }
}
