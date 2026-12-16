//! Safe, bounded zip extraction for the managed preview browser.
//!
//! Every archive entry is validated before writing: absolute paths, `..`
//! traversal, drive prefixes, backslashes, NUL bytes, Windows device names,
//! escaping symlinks, and writing through/over symlinks all reject the archive
//! cleanly. On macOS, after validating every entry in pure Rust, extraction
//! uses `/usr/bin/ditto -x -k --noqtn` so code signatures and attributes are
//! preserved without Gatekeeper quarantine; on Linux and Windows extraction
//! runs in pure Rust with Unix permissions preserved.

use std::{
    collections::HashSet,
    fmt, fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

/// Upper bound on total unpacked bytes (1 GiB; Chrome Headless Shell unpacks to ~300-400 MiB).
const MOST_UNPACKED_BYTES: u64 = 1024 * 1024 * 1024;

/// Upper bound on total zip entries.
const MOST_ENTRIES: usize = 10_000;

/// Maximum symlink target length inside a zip entry.
const MOST_LINK_TARGET_BYTES: u64 = 4096;

/// Copy buffer size when streaming zip entries.
#[cfg(not(target_os = "macos"))]
const CHUNK_BYTES: usize = 64 * 1024;

/// Errors produced while unpacking a verified preview browser archive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UnpackError {
    Unreadable(String),
    Escapes(String),
    TooManyEntries(usize),
    TooLarge(u64),
    MissingExecutable(String),
    ExecutableEscapes(String),
    Io(String),
}

impl fmt::Display for UnpackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(reason) => {
                write!(f, "preview browser archive could not be read: {reason}")
            }
            Self::Escapes(entry) => {
                write!(f, "preview browser archive contains unsafe entry `{entry}`")
            }
            Self::TooManyEntries(limit) => {
                write!(f, "preview browser archive holds more than {limit} entries")
            }
            Self::TooLarge(limit) => {
                write!(f, "preview browser archive expands past {limit} bytes")
            }
            Self::MissingExecutable(path) => write!(
                f,
                "preview browser archive does not contain expected executable `{path}`"
            ),
            Self::ExecutableEscapes(path) => write!(
                f,
                "preview browser executable `{path}` resolves outside the install directory"
            ),
            Self::Io(reason) => write!(f, "could not unpack preview browser archive: {reason}"),
        }
    }
}

impl std::error::Error for UnpackError {}

/// Unpacks `archive` into the empty directory `into` and locates the expected
/// executable at `executable_relative_path` within it.
pub(crate) fn unpack_zip_archive(
    archive: &Path,
    into: &Path,
    executable_relative_path: &str,
) -> Result<PathBuf, UnpackError> {
    fs::create_dir_all(into).map_err(io_error)?;
    validate_zip_entries(archive)?;

    #[cfg(target_os = "macos")]
    {
        extract_with_ditto(archive, into)?;
    }

    #[cfg(not(target_os = "macos"))]
    {
        extract_pure_rust(archive, into)?;
    }

    locate_executable(into, executable_relative_path)
}

/// Validates every entry in `archive` for path containment, link safety, entry
/// count, and declared uncompressed size before writing anything to disk.
fn validate_zip_entries(archive_path: &Path) -> Result<(), UnpackError> {
    let file = fs::File::open(archive_path).map_err(io_error)?;
    let mut archive = zip::ZipArchive::new(io::BufReader::new(file)).map_err(zip_error)?;
    if archive.len() > MOST_ENTRIES {
        return Err(UnpackError::TooManyEntries(MOST_ENTRIES));
    }

    let mut total_uncompressed = 0u64;
    let mut symlink_spots: HashSet<PathBuf> = HashSet::new();

    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(zip_error)?;
        let named = entry.name_raw().escape_ascii().to_string();
        let inside =
            safe_zip_entry_path(&entry).ok_or_else(|| UnpackError::Escapes(named.clone()))?;
        if inside.as_os_str().is_empty() {
            continue;
        }

        // Reject writing through or over any earlier symlink entry.
        let mut prefix = PathBuf::new();
        for component in inside.components() {
            prefix.push(component);
            if symlink_spots.contains(&link_spot(&prefix)) {
                return Err(UnpackError::Escapes(named));
            }
        }

        if entry.is_symlink() {
            let mut target = String::new();
            (&mut entry)
                .take(MOST_LINK_TARGET_BYTES + 1)
                .read_to_string(&mut target)
                .map_err(|error| UnpackError::Unreadable(error.to_string()))?;
            if target.len() as u64 > MOST_LINK_TARGET_BYTES
                || !link_target_stays_inside(&inside, &target)
            {
                return Err(UnpackError::Escapes(named));
            }
            symlink_spots.insert(link_spot(&inside));
        } else if !entry.is_dir() {
            total_uncompressed = total_uncompressed.saturating_add(entry.size());
            if total_uncompressed > MOST_UNPACKED_BYTES {
                return Err(UnpackError::TooLarge(MOST_UNPACKED_BYTES));
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn extract_with_ditto(archive: &Path, into: &Path) -> Result<(), UnpackError> {
    let output = std::process::Command::new("/usr/bin/ditto")
        .args(["-x", "-k", "--noqtn"])
        .arg(archive)
        .arg(into)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(io_error)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(UnpackError::Io(format!(
            "ditto failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

#[cfg(not(target_os = "macos"))]
fn extract_pure_rust(archive_path: &Path, into: &Path) -> Result<(), UnpackError> {
    let file = fs::File::open(archive_path).map_err(io_error)?;
    let mut archive = zip::ZipArchive::new(io::BufReader::new(file)).map_err(zip_error)?;
    let mut total_written = 0u64;
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let mut symlink_spots: HashSet<PathBuf> = HashSet::new();

    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(zip_error)?;
        let named = entry.name_raw().escape_ascii().to_string();
        let inside =
            safe_zip_entry_path(&entry).ok_or_else(|| UnpackError::Escapes(named.clone()))?;
        if inside.as_os_str().is_empty() {
            continue;
        }

        if entry.is_dir() {
            ensure_real_dirs(into, &inside, &symlink_spots, &named)?;
            continue;
        }

        if let Some(parent) = inside.parent() {
            ensure_real_dirs(into, parent, &symlink_spots, &named)?;
        }

        if symlink_spots.contains(&link_spot(&inside)) {
            return Err(UnpackError::Escapes(named));
        }

        let target_path = into.join(&inside);
        if entry.is_symlink() {
            let mut link_target = String::new();
            (&mut entry)
                .take(MOST_LINK_TARGET_BYTES + 1)
                .read_to_string(&mut link_target)
                .map_err(|error| UnpackError::Unreadable(error.to_string()))?;
            if link_target.len() as u64 > MOST_LINK_TARGET_BYTES
                || !link_target_stays_inside(&inside, &link_target)
            {
                return Err(UnpackError::Escapes(named));
            }
            remove_existing_file_or_reject(&target_path, &named)?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&link_target, &target_path).map_err(io_error)?;
            symlink_spots.insert(link_spot(&inside));
            continue;
        }

        remove_existing_file_or_reject(&target_path, &named)?;
        let mut out_file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target_path)
            .map_err(io_error)?;

        loop {
            let read = entry.read(&mut buffer).map_err(|error| {
                UnpackError::Unreadable(format!("could not read `{named}`: {error}"))
            })?;
            if read == 0 {
                break;
            }
            total_written = total_written.saturating_add(read as u64);
            if total_written > MOST_UNPACKED_BYTES {
                return Err(UnpackError::TooLarge(MOST_UNPACKED_BYTES));
            }
            io::Write::write_all(&mut out_file, &buffer[..read]).map_err(io_error)?;
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = entry.unix_mode().unwrap_or(0o644) & 0o755;
            out_file
                .set_permissions(fs::Permissions::from_mode(mode))
                .map_err(io_error)?;
        }
    }

    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn ensure_real_dirs(
    root: &Path,
    inside: &Path,
    symlink_spots: &HashSet<PathBuf>,
    named: &str,
) -> Result<(), UnpackError> {
    let mut at = root.to_owned();
    let mut within = PathBuf::new();
    for component in inside.components() {
        at.push(component);
        within.push(component);
        if symlink_spots.contains(&link_spot(&within)) {
            return Err(UnpackError::Escapes(named.to_owned()));
        }
        match fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(UnpackError::Escapes(named.to_owned()));
            }
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(UnpackError::Unreadable(format!(
                    "`{named}` lies beneath a file"
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&at).map_err(io_error)?;
            }
            Err(error) => return Err(io_error(error)),
        }
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn remove_existing_file_or_reject(path: &Path, named: &str) -> Result<(), UnpackError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(UnpackError::Escapes(named.to_owned())),
        Ok(meta) if meta.is_dir() => Err(UnpackError::Unreadable(format!(
            "`{named}` is both a directory and a file"
        ))),
        Ok(_) => fs::remove_file(path).map_err(io_error),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(error)),
    }
}

/// Locates `executable_relative_path` inside `root`, ensures it resolves inside
/// `root` and is a regular file, and marks it executable on Unix.
pub(crate) fn locate_executable(
    root: &Path,
    executable_relative_path: &str,
) -> Result<PathBuf, UnpackError> {
    let mut relative = PathBuf::new();
    for part in executable_relative_path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(UnpackError::MissingExecutable(
                executable_relative_path.to_owned(),
            ));
        }
        relative.push(part);
    }

    let placed = root.join(&relative);
    let resolved = match dunce::canonicalize(&placed) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(UnpackError::MissingExecutable(
                executable_relative_path.to_owned(),
            ));
        }
        Err(error) => return Err(io_error(error)),
    };
    let canonical_root = dunce::canonicalize(root).map_err(io_error)?;
    if !resolved.starts_with(&canonical_root) {
        return Err(UnpackError::ExecutableEscapes(
            executable_relative_path.to_owned(),
        ));
    }
    let metadata = fs::metadata(&resolved).map_err(io_error)?;
    if !metadata.is_file() {
        return Err(UnpackError::MissingExecutable(
            executable_relative_path.to_owned(),
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = metadata.permissions().mode();
        if mode & 0o111 == 0 {
            fs::set_permissions(&resolved, fs::Permissions::from_mode(mode | 0o755))
                .map_err(io_error)?;
        }
    }

    Ok(placed)
}

fn safe_zip_entry_path(entry: &zip::read::ZipFile<'_, impl Read>) -> Option<PathBuf> {
    let raw = entry.name_raw();
    if raw.starts_with(b"/") || raw.starts_with(b"\\") || raw.get(1) == Some(&b':') {
        return None;
    }
    let enclosed = entry.enclosed_name()?;
    let mut inside = PathBuf::new();
    for component in enclosed.components() {
        match component {
            Component::Normal(part) => {
                let text = part.to_string_lossy();
                if !is_safe_filename_segment(&text) {
                    return None;
                }
                inside.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(inside)
}

fn is_safe_filename_segment(part: &str) -> bool {
    if part.is_empty() || part.contains([':', '\\', '\0']) {
        return false;
    }
    if cfg!(windows) {
        if part.ends_with(['.', ' ']) {
            return false;
        }
        let stem = part
            .split('.')
            .next()
            .unwrap_or(part)
            .trim_end_matches(' ')
            .to_ascii_uppercase();
        if matches!(
            stem.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "CONIN$"
                | "CONOUT$"
                | "COM0"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT0"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        ) {
            return false;
        }
    }
    true
}

fn link_target_stays_inside(entry: &Path, target: &str) -> bool {
    if target.is_empty() || target.starts_with('/') || target.contains(['\\', ':', '\0']) {
        return false;
    }
    let depth = entry
        .parent()
        .map_or(0, |parent| parent.components().count());
    let mut climbs = 0usize;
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

fn link_spot(inside: &Path) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(inside.to_string_lossy().to_lowercase())
    } else {
        inside.to_owned()
    }
}

fn io_error(error: io::Error) -> UnpackError {
    UnpackError::Io(error.to_string())
}

fn zip_error(error: zip::result::ZipError) -> UnpackError {
    UnpackError::Unreadable(error.to_string())
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn build_zip(entries: &[(&str, &[u8])]) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut writer = zip::ZipWriter::new(file.reopen().unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .unix_permissions(0o755);
        for (name, content) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap();
        file
    }

    #[test]
    fn valid_zip_unpacks_and_locates_expected_executable() {
        let archive = build_zip(&[
            (
                "chrome-headless-shell-win64/chrome-headless-shell.exe",
                b"bin",
            ),
            ("chrome-headless-shell-win64/icudtl.dat", b"icu"),
        ]);
        let dest = tempfile::tempdir().unwrap();
        let executable = unpack_zip_archive(
            archive.path(),
            dest.path(),
            "chrome-headless-shell-win64/chrome-headless-shell.exe",
        )
        .expect("valid archive must unpack");
        assert_eq!(fs::read(&executable).unwrap(), b"bin");
        assert_eq!(
            fs::read(dest.path().join("chrome-headless-shell-win64/icudtl.dat")).unwrap(),
            b"icu"
        );
    }

    #[test]
    fn zip_with_path_traversal_is_rejected_without_writing_outside() {
        let archive = build_zip(&[
            ("../escaped.txt", b"bad"),
            (
                "chrome-headless-shell-win64/chrome-headless-shell.exe",
                b"bin",
            ),
        ]);
        let outer = tempfile::tempdir().unwrap();
        let dest = outer.path().join("inner");
        let error = unpack_zip_archive(
            archive.path(),
            &dest,
            "chrome-headless-shell-win64/chrome-headless-shell.exe",
        )
        .expect_err("path traversal must be rejected");
        assert!(matches!(error, UnpackError::Escapes(_)), "{error:?}");
        assert!(!outer.path().join("escaped.txt").exists());
    }

    #[test]
    fn zip_missing_expected_executable_is_rejected() {
        let archive = build_zip(&[("chrome-headless-shell-win64/other.txt", b"x")]);
        let dest = tempfile::tempdir().unwrap();
        let error = unpack_zip_archive(
            archive.path(),
            dest.path(),
            "chrome-headless-shell-win64/chrome-headless-shell.exe",
        )
        .expect_err("missing executable must fail");
        assert!(
            matches!(error, UnpackError::MissingExecutable(_)),
            "{error:?}"
        );
    }
}
