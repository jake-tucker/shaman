//! Safe, bounded zip extraction for the managed preview browser.
//!
//! Reuses Shaman's shared archive containment and extraction rules from
//! `crate::provider::acp_registry::unpack` (path traversal, symlink containment,
//! Windows reserved device names, and size/entry/time bounds). On macOS, after
//! validating all archive entries in pure Rust, extraction delegates to
//! `/usr/bin/ditto -x -k --noqtn` so code signatures and attributes come through
//! whole without Gatekeeper quarantine.

use std::{
    fmt, fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[cfg(target_os = "macos")]
use crate::provider::acp_registry::unpack::validate_zip;
#[cfg(not(target_os = "macos"))]
use crate::provider::acp_registry::unpack::{ArchiveKind, unpack};
use crate::provider::acp_registry::unpack::{
    UnpackBounds, UnpackFailure, locate_command, relative_command,
};

/// Bounds for unpacking a Chrome Headless Shell archive (1 GiB, 10,000 entries, 5 minutes).
const PREVIEW_BROWSER_UNPACK_BOUNDS: UnpackBounds = UnpackBounds {
    most_bytes: 1024 * 1024 * 1024,
    most_entries: 10_000,
    timeout: Duration::from_secs(300),
};

/// Errors produced while unpacking a verified preview browser archive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UnpackError {
    Unreadable(String),
    Escapes(String),
    TooManyEntries(u64),
    TooLarge(u64),
    TimedOut,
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
            Self::TimedOut => f.write_str("preview browser archive took too long to unpack"),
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

impl From<UnpackFailure> for UnpackError {
    fn from(failure: UnpackFailure) -> Self {
        match failure {
            UnpackFailure::Escapes(entry) => Self::Escapes(entry),
            UnpackFailure::TooLarge(limit) => Self::TooLarge(limit),
            UnpackFailure::TooManyEntries(limit) => Self::TooManyEntries(limit),
            UnpackFailure::TimedOut => Self::TimedOut,
            UnpackFailure::MissingCommand(path) | UnpackFailure::MalformedCommand(path) => {
                Self::MissingExecutable(path)
            }
            UnpackFailure::CommandEscapes(path) => Self::ExecutableEscapes(path),
            UnpackFailure::Io(reason) => Self::Io(reason),
            UnpackFailure::Unreadable(reason)
            | UnpackFailure::Installer(reason)
            | UnpackFailure::UnsupportedArchive(reason) => Self::Unreadable(reason),
        }
    }
}

/// Unpacks `archive` into the empty directory `into` and locates the expected
/// executable at `executable_relative_path` within it.
pub(crate) fn unpack_zip_archive(
    archive: &Path,
    into: &Path,
    executable_relative_path: &str,
) -> Result<PathBuf, UnpackError> {
    let relative = relative_command(executable_relative_path)
        .ok_or_else(|| UnpackError::MissingExecutable(executable_relative_path.to_owned()))?;
    fs::create_dir_all(into).map_err(|error| UnpackError::Io(error.to_string()))?;

    #[cfg(target_os = "macos")]
    {
        validate_zip(archive, PREVIEW_BROWSER_UNPACK_BOUNDS)?;
        extract_with_ditto(archive, into)?;
        Ok(locate_command(into, &relative)?)
    }

    #[cfg(not(target_os = "macos"))]
    {
        Ok(unpack(
            ArchiveKind::Zip,
            archive,
            into,
            &relative,
            PREVIEW_BROWSER_UNPACK_BOUNDS,
        )?)
    }
}

/// Locates `executable_relative_path` inside `root` and ensures it resolves
/// within `root` as a regular file, marking it executable on Unix.
pub(crate) fn locate_executable(
    root: &Path,
    executable_relative_path: &str,
) -> Result<PathBuf, UnpackError> {
    let relative = relative_command(executable_relative_path)
        .ok_or_else(|| UnpackError::MissingExecutable(executable_relative_path.to_owned()))?;
    Ok(locate_command(root, &relative)?)
}

#[cfg(target_os = "macos")]
fn extract_with_ditto(archive: &Path, into: &Path) -> Result<(), UnpackError> {
    let output = std::process::Command::new("/usr/bin/ditto")
        .args(["-x", "-k", "--noqtn"])
        .arg(archive)
        .arg(into)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| UnpackError::Io(error.to_string()))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(UnpackError::Io(format!(
            "ditto failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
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
