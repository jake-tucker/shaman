//! Server-owned managed Chrome Headless Shell installation and diagnostics.
//!
//! Shaman manages a pinned `chrome-headless-shell` installation beneath its
//! data directory (`<data_dir>/preview-browser/`), independent of desktop web
//! views. This module owns:
//! - platform pinning (version, download URL, exact byte length, SHA-256),
//! - streaming download verification and safe archive extraction,
//! - shared single-flight and cross-process locked storage with corruption recovery,
//! - actionable diagnostics and sandboxed launch smoke-checks.

pub mod diagnostics;
pub mod fetch;
pub mod manifest;
pub mod store;
pub mod unpack;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use tokio::sync::{Mutex, watch};

pub use diagnostics::{
    BrowserProbe, CheckStatus, DEFAULT_LAUNCH_TIMEOUT, DiagnosticCheck, DiagnosticKind,
    DiagnosticProblem, DiagnosticReport, FALLBACK_NOTE, FORBIDDEN_SANDBOX_FLAGS, HostReport,
    InstalledBrowserInfo, LaunchFailure, PermissionsFailure, RealBrowserProbe, SMOKE_PROBE_MARKER,
    SmokeCheckSuccess, classify_launch_failure, parse_ldd_missing, sandboxed_smoke_args,
};
pub use fetch::{
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_DOWNLOAD_IDLE_TIMEOUT, DownloadError, InstallProgress,
    PreviewBrowserHttp, sha256_bytes,
};
pub use manifest::{
    BrowserManifest, BrowserPlatform, HostSpec, PINNED_VERSION, PinnedArchive, UnsupportedHost,
};
pub use store::{
    InstallError, InstallOptions, InstallOutcome, InstallReceipt, InstalledBrowser, InstalledState,
    PREVIEW_BROWSER_DIR, VERIFIED_RECEIPT_FILE,
};
pub use unpack::UnpackError;

use store::BrowserStore;

/// Shared state of an in-process installation joined by concurrent callers.
#[derive(Clone, Debug)]
struct InFlightInstall {
    progress_rx: watch::Receiver<Option<InstallProgress>>,
    result_rx: watch::Receiver<Option<Result<InstallOutcome, InstallError>>>,
}

/// Public manager coordinating installation, verification, sharing, and
/// diagnostics for a server's managed preview browser.
#[derive(Clone)]
pub struct PreviewBrowserManager {
    data_dir: PathBuf,
    store: BrowserStore,
    manifest: BrowserManifest,
    host: HostSpec,
    http: PreviewBrowserHttp,
    probe: Arc<dyn BrowserProbe>,
    download_idle_timeout: Duration,
    launch_timeout: Duration,
    in_flight: Arc<Mutex<Option<InFlightInstall>>>,
}

impl PreviewBrowserManager {
    /// Creates a manager for Shaman's `data_dir` using the release-pinned
    /// Chrome Headless Shell manifest, the current host, HTTPS-only downloads,
    /// and the real sandboxed browser probe.
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        let store = BrowserStore::under_data_dir(&data_dir);
        Self {
            data_dir,
            store,
            manifest: BrowserManifest::pinned(),
            host: HostSpec::current(),
            http: PreviewBrowserHttp::new(),
            probe: Arc::new(RealBrowserProbe),
            download_idle_timeout: DEFAULT_DOWNLOAD_IDLE_TIMEOUT,
            launch_timeout: DEFAULT_LAUNCH_TIMEOUT,
            in_flight: Arc::new(Mutex::new(None)),
        }
    }

    pub fn with_manifest(mut self, manifest: BrowserManifest) -> Self {
        self.manifest = manifest;
        self
    }

    pub fn with_host(mut self, host: HostSpec) -> Self {
        self.host = host;
        self
    }

    pub fn with_http(mut self, http: PreviewBrowserHttp) -> Self {
        self.http = http;
        self
    }

    pub fn with_probe(mut self, probe: Arc<dyn BrowserProbe>) -> Self {
        self.probe = probe;
        self
    }

    pub fn with_download_idle_timeout(mut self, timeout: Duration) -> Self {
        self.download_idle_timeout = timeout;
        self
    }

    pub fn with_launch_timeout(mut self, timeout: Duration) -> Self {
        self.launch_timeout = timeout;
        self
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn storage_root(&self) -> &Path {
        self.store.root()
    }

    pub fn host(&self) -> &HostSpec {
        &self.host
    }

    pub fn manifest(&self) -> &BrowserManifest {
        &self.manifest
    }

    /// Inspects the current on-disk installation state without downloading or launching.
    pub fn installed(&self) -> Result<InstalledState, UnsupportedHost> {
        let pinned = self.manifest.for_host(&self.host)?;
        Ok(self.store.inspect(pinned))
    }

    /// Ensures the pinned preview browser is installed and verified beneath
    /// `<data_dir>/preview-browser/`.
    ///
    /// - Reuses an already-verified installation unless `options.force` is set.
    /// - Coalesces concurrent in-process callers onto a single download while
    ///   streaming progress to every caller.
    /// - Serializes cross-process installations via an exclusive advisory lock.
    /// - Automatically recovers from a corrupt or incomplete installation.
    pub async fn install(
        &self,
        options: InstallOptions,
        mut on_progress: impl FnMut(InstallProgress),
    ) -> Result<InstallOutcome, InstallError> {
        self.manifest
            .validate()
            .map_err(InstallError::InvalidManifest)?;
        let pinned = self
            .manifest
            .for_host(&self.host)
            .map_err(InstallError::UnsupportedHost)?
            .clone();

        // Fast path: reuse an already verified install without locking or coalescing.
        if !options.force {
            let store = self.store.clone();
            let pinned_check = pinned.clone();
            let state = tokio::task::spawn_blocking(move || store.inspect(&pinned_check))
                .await
                .map_err(|error| InstallError::Io(error.to_string()))?;
            if let InstalledState::Ready(browser) = state {
                on_progress(InstallProgress::Complete);
                return Ok(InstallOutcome::Reused(browser));
            }
        }

        // Check writable permissions before attempting to download.
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.check_writable())
            .await
            .map_err(|error| InstallError::Io(error.to_string()))?
            .map_err(|(path, reason)| InstallError::Permissions { path, reason })?;

        // Single-flight coalescing across concurrent in-process callers.
        let leader = {
            let mut guard = self.in_flight.lock().await;
            if let Some(existing) = guard.as_ref() {
                Err(existing.clone())
            } else {
                let (progress_tx, progress_rx) = watch::channel(None);
                let (result_tx, result_rx) = watch::channel(None);
                *guard = Some(InFlightInstall {
                    progress_rx,
                    result_rx,
                });
                Ok((progress_tx, result_tx))
            }
        };

        match leader {
            Ok((progress_tx, result_tx)) => {
                let outcome = self
                    .store
                    .install_locked(
                        &self.http,
                        &pinned,
                        options,
                        self.download_idle_timeout,
                        |progress| {
                            let _ = progress_tx.send(Some(progress.clone()));
                            on_progress(progress);
                        },
                    )
                    .await;

                {
                    let mut guard = self.in_flight.lock().await;
                    *guard = None;
                }
                let _ = result_tx.send(Some(outcome.clone()));
                outcome
            }
            Err(mut follower) => {
                if let Some(progress) = follower.progress_rx.borrow().clone() {
                    on_progress(progress);
                }
                loop {
                    if let Some(result) = follower.result_rx.borrow().clone() {
                        return result;
                    }
                    tokio::select! {
                        changed = follower.progress_rx.changed() => {
                            if changed.is_ok()
                                && let Some(progress) = follower.progress_rx.borrow().clone()
                            {
                                on_progress(progress);
                            }
                        }
                        changed = follower.result_rx.changed() => {
                            if changed.is_err() {
                                return Err(InstallError::Io(
                                    "in-flight preview browser installation exited unexpectedly"
                                        .to_owned(),
                                ));
                            }
                        }
                    }
                }
            }
        }
    }

    /// Runs full non-downloading diagnostics, including a real sandboxed launch
    /// smoke-check when a verified installation is present.
    pub async fn diagnose(&self) -> DiagnosticReport {
        let pinned_result = self.manifest.for_host(&self.host).cloned();
        let (platform, installed_state) = match pinned_result {
            Ok(pinned) => {
                let store = self.store.clone();
                let platform = pinned.platform;
                let state = tokio::task::spawn_blocking(move || store.inspect(&pinned))
                    .await
                    .unwrap_or_else(|error| InstalledState::Corrupt {
                        install_dir: self.store.root().to_path_buf(),
                        reason: error.to_string(),
                    });
                (Ok(platform), Some(state))
            }
            Err(unsupported) => (Err(unsupported), None),
        };

        diagnostics::run_diagnostics(
            &self.host,
            &self.data_dir,
            &self.manifest.version,
            platform,
            installed_state,
            self.probe.as_ref(),
            self.launch_timeout,
        )
        .await
    }
}
