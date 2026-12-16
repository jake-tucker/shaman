//! Managed preview browser storage under Shaman's data directory.
//!
//! Layout under `<data_dir>/preview-browser/`:
//! - `install.lock`: advisory cross-process lock serializing installation and recovery.
//! - `installs/<platform>/<version>/`: verified unpacked Chrome Headless Shell plus
//!   `.shaman-verified.json` receipt.
//! - `staging/<uuid>/`: temporary download and extraction workspace, cleaned on
//!   completion, failure, and before subsequent installs.

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use fs2::FileExt as _;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    fetch::{DownloadError, InstallProgress, PreviewBrowserHttp, download_verified, sha256_file},
    manifest::{BrowserPlatform, PinnedArchive},
    unpack::{UnpackError, locate_executable, unpack_zip_archive},
};

/// Top-level directory name beneath Shaman's data directory.
pub const PREVIEW_BROWSER_DIR: &str = "preview-browser";

/// Filename of the verification receipt written inside an installed version directory.
pub const VERIFIED_RECEIPT_FILE: &str = ".shaman-verified.json";

/// Advisory lock file serializing installs across processes sharing a data directory.
const INSTALL_LOCK_FILE: &str = "install.lock";

/// Verified installation metadata persisted in `.shaman-verified.json`.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct InstallReceipt {
    pub version: String,
    pub platform: BrowserPlatform,
    pub archive_length: u64,
    pub archive_sha256: String,
    pub executable_relative_path: String,
    pub executable_length: u64,
    pub executable_sha256: String,
}

/// A verified, ready-to-launch Chrome Headless Shell installation on disk.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct InstalledBrowser {
    pub version: String,
    pub platform: BrowserPlatform,
    pub install_dir: PathBuf,
    pub executable_path: PathBuf,
    pub archive_length: u64,
    pub archive_sha256: String,
}

/// On-disk state of the pinned preview browser installation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InstalledState {
    NotInstalled,
    Ready(InstalledBrowser),
    Corrupt {
        install_dir: PathBuf,
        reason: String,
    },
}

/// Options controlling an installation call.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InstallOptions {
    /// Re-download and replace even when a valid installation is already present.
    pub force: bool,
}

/// Result of [`super::PreviewBrowserManager::install`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InstallOutcome {
    /// Downloaded, verified, unpacked, and promoted a fresh installation.
    Installed(InstalledBrowser),
    /// Reused an existing verified installation without downloading.
    Reused(InstalledBrowser),
}

impl InstallOutcome {
    pub fn browser(&self) -> &InstalledBrowser {
        match self {
            Self::Installed(browser) | Self::Reused(browser) => browser,
        }
    }

    pub fn was_reused(&self) -> bool {
        matches!(self, Self::Reused(_))
    }
}

/// Errors produced while installing the managed preview browser.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InstallError {
    UnsupportedHost(super::manifest::UnsupportedHost),
    InvalidManifest(String),
    Permissions { path: PathBuf, reason: String },
    Download(DownloadError),
    Unpack(UnpackError),
    Io(String),
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedHost(error) => write!(f, "{error}"),
            Self::InvalidManifest(reason) => {
                write!(f, "invalid preview browser manifest: {reason}")
            }
            Self::Permissions { path, reason } => write!(
                f,
                "permission denied accessing `{}`: {reason}",
                path.display()
            ),
            Self::Download(error) => write!(f, "{error}"),
            Self::Unpack(error) => write!(f, "{error}"),
            Self::Io(reason) => write!(f, "preview browser storage error: {reason}"),
        }
    }
}

impl std::error::Error for InstallError {}

/// Filesystem store under `<data_dir>/preview-browser/`.
#[derive(Clone, Debug)]
pub(crate) struct BrowserStore {
    root: PathBuf,
}

impl BrowserStore {
    pub(crate) fn under_data_dir(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join(PREVIEW_BROWSER_DIR),
        }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn install_dir(&self, pinned: &PinnedArchive) -> PathBuf {
        self.root
            .join("installs")
            .join(pinned.platform.as_str())
            .join(&pinned.version)
    }

    fn lock_path(&self) -> PathBuf {
        self.root.join(INSTALL_LOCK_FILE)
    }

    fn staging_root(&self) -> PathBuf {
        self.root.join("staging")
    }

    /// Inspects whether `pinned` is installed and intact under this store.
    pub(crate) fn inspect(&self, pinned: &PinnedArchive) -> InstalledState {
        let install_dir = self.install_dir(pinned);
        if !install_dir.exists() {
            return InstalledState::NotInstalled;
        }
        if !install_dir.is_dir() {
            return InstalledState::Corrupt {
                install_dir,
                reason: "install path is not a directory".to_owned(),
            };
        }

        let receipt_path = install_dir.join(VERIFIED_RECEIPT_FILE);
        let receipt_bytes = match fs::read(&receipt_path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return InstalledState::Corrupt {
                    install_dir,
                    reason: "missing verification receipt (incomplete or interrupted install)"
                        .to_owned(),
                };
            }
            Err(error) => {
                return InstalledState::Corrupt {
                    install_dir,
                    reason: format!("could not read verification receipt: {error}"),
                };
            }
        };

        let receipt: InstallReceipt = match serde_json::from_slice(&receipt_bytes) {
            Ok(receipt) => receipt,
            Err(error) => {
                return InstalledState::Corrupt {
                    install_dir,
                    reason: format!("verification receipt is corrupt: {error}"),
                };
            }
        };

        if receipt.version != pinned.version
            || receipt.platform != pinned.platform
            || receipt.archive_length != pinned.length
            || receipt.archive_sha256 != pinned.sha256
            || receipt.executable_relative_path != pinned.executable_relative_path
        {
            return InstalledState::Corrupt {
                install_dir,
                reason: "verification receipt does not match the pinned browser manifest"
                    .to_owned(),
            };
        }

        let executable_path = match verify_installed_executable(
            &install_dir,
            &pinned.executable_relative_path,
            receipt.executable_length,
            &receipt.executable_sha256,
        ) {
            Ok(path) => path,
            Err(reason) => {
                return InstalledState::Corrupt {
                    install_dir,
                    reason,
                };
            }
        };

        InstalledState::Ready(InstalledBrowser {
            version: pinned.version.clone(),
            platform: pinned.platform,
            install_dir,
            executable_path,
            archive_length: pinned.length,
            archive_sha256: pinned.sha256.clone(),
        })
    }

    /// Checks whether the preview browser storage location can be created and written to.
    pub(crate) fn check_writable(&self) -> Result<(), (PathBuf, String)> {
        if let Err(error) = fs::create_dir_all(&self.root) {
            return Err((self.root.clone(), error.to_string()));
        }
        let probe = self
            .root
            .join(format!(".write-probe-{}", Uuid::new_v4().simple()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(file) => {
                drop(file);
                let _ = fs::remove_file(&probe);
                Ok(())
            }
            Err(error) => Err((self.root.clone(), error.to_string())),
        }
    }

    /// Installs `pinned` under the exclusive cross-process file lock, reusing an
    /// existing verified install unless `options.force` is set.
    pub(crate) async fn install_locked(
        &self,
        http: &PreviewBrowserHttp,
        pinned: &PinnedArchive,
        options: InstallOptions,
        idle_timeout: Duration,
        mut on_progress: impl FnMut(InstallProgress),
    ) -> Result<InstallOutcome, InstallError> {
        let store = self.clone();
        let _lock = tokio::task::spawn_blocking(move || store.acquire_lock())
            .await
            .map_err(|error| InstallError::Io(error.to_string()))??;

        // Re-check after acquiring the cross-process lock: another process may have
        // completed the installation while we waited.
        if !options.force {
            let store = self.clone();
            let pinned_check = pinned.clone();
            let existing = tokio::task::spawn_blocking(move || store.inspect(&pinned_check))
                .await
                .map_err(|error| InstallError::Io(error.to_string()))?;
            if let InstalledState::Ready(browser) = existing {
                on_progress(InstallProgress::Complete);
                return Ok(InstallOutcome::Reused(browser));
            }
        }

        // Clean any leftover staging directories from crashed prior runs while holding the lock.
        let staging_root = self.staging_root();
        let staging_dir = staging_root.join(Uuid::new_v4().simple().to_string());
        let staging_setup = staging_dir.clone();
        let staging_root_setup = staging_root.clone();
        tokio::task::spawn_blocking(move || -> Result<(), InstallError> {
            let _ = fs::remove_dir_all(&staging_root_setup);
            fs::create_dir_all(&staging_setup).map_err(|error| map_fs_error(&staging_setup, error))
        })
        .await
        .map_err(|error| InstallError::Io(error.to_string()))??;

        let archive_path = staging_dir.join("archive.zip");
        let unpacked_dir = staging_dir.join("unpacked");
        let backup_dir = staging_dir.join("previous");

        let outcome = async {
            download_verified(http, pinned, &archive_path, idle_timeout, &mut on_progress)
                .await
                .map_err(InstallError::Download)?;

            on_progress(InstallProgress::Extracting);

            let archive_for_unpack = archive_path.clone();
            let unpacked_for_unpack = unpacked_dir.clone();
            let pinned_for_unpack = pinned.clone();
            let install_dir = self.install_dir(pinned);
            let backup_for_swap = backup_dir.clone();

            let browser =
                tokio::task::spawn_blocking(move || -> Result<InstalledBrowser, InstallError> {
                    let staged_executable = unpack_zip_archive(
                        &archive_for_unpack,
                        &unpacked_for_unpack,
                        &pinned_for_unpack.executable_relative_path,
                    )
                    .map_err(InstallError::Unpack)?;

                    let (executable_length, executable_sha256) = sha256_file(&staged_executable)
                        .map_err(|error| map_fs_error(&staged_executable, error))?;

                    let receipt = InstallReceipt {
                        version: pinned_for_unpack.version.clone(),
                        platform: pinned_for_unpack.platform,
                        archive_length: pinned_for_unpack.length,
                        archive_sha256: pinned_for_unpack.sha256.clone(),
                        executable_relative_path: pinned_for_unpack
                            .executable_relative_path
                            .clone(),
                        executable_length,
                        executable_sha256,
                    };
                    let receipt_bytes = serde_json::to_vec_pretty(&receipt)
                        .map_err(|error| InstallError::Io(error.to_string()))?;
                    let receipt_path = unpacked_for_unpack.join(VERIFIED_RECEIPT_FILE);
                    fs::write(&receipt_path, receipt_bytes)
                        .map_err(|error| map_fs_error(&receipt_path, error))?;

                    if let Some(parent) = install_dir.parent() {
                        fs::create_dir_all(parent).map_err(|error| map_fs_error(parent, error))?;
                    }

                    let moved_existing = if install_dir.exists() {
                        fs::rename(&install_dir, &backup_for_swap)
                            .map_err(|error| map_fs_error(&install_dir, error))?;
                        true
                    } else {
                        false
                    };

                    if let Err(error) = fs::rename(&unpacked_for_unpack, &install_dir) {
                        if moved_existing {
                            let _ = fs::rename(&backup_for_swap, &install_dir);
                        }
                        return Err(map_fs_error(&install_dir, error));
                    }

                    let executable_path = locate_executable(
                        &install_dir,
                        &pinned_for_unpack.executable_relative_path,
                    )
                    .map_err(InstallError::Unpack)?;

                    Ok(InstalledBrowser {
                        version: pinned_for_unpack.version,
                        platform: pinned_for_unpack.platform,
                        install_dir,
                        executable_path,
                        archive_length: pinned_for_unpack.length,
                        archive_sha256: pinned_for_unpack.sha256,
                    })
                })
                .await
                .map_err(|error| InstallError::Io(error.to_string()))??;

            on_progress(InstallProgress::Complete);
            Ok(InstallOutcome::Installed(browser))
        }
        .await;

        // Always clean up staging artifacts, whether the install succeeded or failed.
        let staging_cleanup = staging_dir;
        let _ = tokio::task::spawn_blocking(move || fs::remove_dir_all(&staging_cleanup)).await;

        outcome
    }

    fn acquire_lock(&self) -> Result<fs::File, InstallError> {
        fs::create_dir_all(&self.root).map_err(|error| map_fs_error(&self.root, error))?;
        let lock_path = self.lock_path();
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|error| map_fs_error(&lock_path, error))?;
        file.lock_exclusive()
            .map_err(|error| map_fs_error(&lock_path, error))?;
        Ok(file)
    }
}

fn verify_installed_executable(
    install_dir: &Path,
    executable_relative_path: &str,
    expected_length: u64,
    expected_sha256: &str,
) -> Result<PathBuf, String> {
    let mut relative = PathBuf::new();
    for segment in executable_relative_path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!(
                "invalid executable relative path `{executable_relative_path}`"
            ));
        }
        relative.push(segment);
    }

    let placed = install_dir.join(&relative);
    let resolved = match dunce::canonicalize(&placed) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(format!(
                "browser executable `{executable_relative_path}` is missing"
            ));
        }
        Err(error) => {
            return Err(format!(
                "could not resolve browser executable `{executable_relative_path}`: {error}"
            ));
        }
    };
    let canonical_dir = dunce::canonicalize(install_dir)
        .map_err(|error| format!("could not resolve install directory: {error}"))?;
    if !resolved.starts_with(&canonical_dir) {
        return Err(format!(
            "browser executable `{executable_relative_path}` resolves outside its install directory"
        ));
    }
    let metadata = fs::metadata(&resolved)
        .map_err(|error| format!("could not stat browser executable: {error}"))?;
    if !metadata.is_file() {
        return Err(format!(
            "browser executable `{executable_relative_path}` is not a regular file"
        ));
    }

    let (actual_length, actual_sha256) = sha256_file(&resolved)
        .map_err(|error| format!("could not hash browser executable: {error}"))?;
    if actual_length != expected_length || actual_sha256 != expected_sha256 {
        return Err(format!(
            "browser executable `{executable_relative_path}` does not match verified install receipt"
        ));
    }

    Ok(placed)
}

fn map_fs_error(path: &Path, error: io::Error) -> InstallError {
    if error.kind() == io::ErrorKind::PermissionDenied {
        InstallError::Permissions {
            path: path.to_path_buf(),
            reason: error.to_string(),
        }
    } else {
        InstallError::Io(format!("{}: {error}", path.display()))
    }
}
