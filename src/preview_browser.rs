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
pub mod network;
pub mod store;
pub mod unpack;

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use tokio::{
    sync::{broadcast, watch},
    task::AbortHandle,
};

pub use diagnostics::{
    BrowserProbe, CheckStatus, DEFAULT_LAUNCH_TIMEOUT, DEFAULT_LDD_TIMEOUT, DependencyCheck,
    DiagnosticCheck, DiagnosticKind, DiagnosticProblem, DiagnosticReport, FALLBACK_NOTE,
    FORBIDDEN_SANDBOX_FLAGS, HostReport, InstalledBrowserInfo, LaunchFailure, PermissionsFailure,
    RealBrowserProbe, SMOKE_PROBE_MARKER, SmokeCheckSuccess, classify_launch_failure,
    parse_ldd_missing, sandboxed_smoke_args,
};
pub use fetch::{
    DEFAULT_CONNECT_TIMEOUT, DEFAULT_DOWNLOAD_IDLE_TIMEOUT, DownloadError, InstallProgress,
    PreviewBrowserHttp, sha256_bytes,
};
pub use manifest::{
    BrowserManifest, BrowserPlatform, HostOs, HostSpec, PINNED_VERSION, PinnedArchive,
    UnsupportedHost,
};
pub use network::{
    FixedNetworkPolicyProbe, NetworkConstraintKind, NetworkPolicy, NetworkPolicyProbe,
    SystemNetworkPolicyProbe,
};
pub use store::{
    InstallError, InstallOptions, InstallOutcome, InstallReceipt, InstalledBrowser, InstalledState,
    PREVIEW_BROWSER_DIR, VERIFIED_RECEIPT_FILE,
};
pub use unpack::UnpackError;

use store::BrowserStore;

/// Active in-process installation shared by concurrent callers.
///
/// The work runs inside a detached background Tokio task guarded by
/// [`TaskCleanupGuard`], while every caller holds a [`WaiterGuard`]. If one
/// caller is cancelled while others remain, the background task finishes
/// cleanly for the remaining callers; if the last caller is cancelled, the
/// task is aborted and the slot is cleared immediately so `in_flight` can
/// never be poisoned.
type InstallResult = Result<InstallOutcome, InstallError>;

struct InFlightSlot {
    id: u64,
    waiters: usize,
    latest_progress: Arc<Mutex<Option<InstallProgress>>>,
    progress_tx: broadcast::Sender<InstallProgress>,
    result_rx: watch::Receiver<Option<InstallResult>>,
    task: AbortHandle,
}

struct JoinedInstall {
    _guard: WaiterGuard,
    initial_progress: Option<InstallProgress>,
    latest_progress: Arc<Mutex<Option<InstallProgress>>>,
    progress_rx: broadcast::Receiver<InstallProgress>,
    result_rx: watch::Receiver<Option<InstallResult>>,
}

type InFlightState = Arc<Mutex<Option<InFlightSlot>>>;

struct WaiterGuard {
    state: InFlightState,
    id: u64,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = guard.as_mut()
            && slot.id == self.id
        {
            slot.waiters = slot.waiters.saturating_sub(1);
            if slot.waiters == 0
                && let Some(removed) = guard.take()
            {
                removed.task.abort();
            }
        }
    }
}

struct TaskCleanupGuard {
    state: InFlightState,
    id: u64,
}

impl Drop for TaskCleanupGuard {
    fn drop(&mut self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|slot| slot.id == self.id) {
            *guard = None;
        }
    }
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
    in_flight: InFlightState,
    next_install_id: Arc<AtomicU64>,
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
            probe: Arc::new(RealBrowserProbe::new()),
            download_idle_timeout: DEFAULT_DOWNLOAD_IDLE_TIMEOUT,
            launch_timeout: DEFAULT_LAUNCH_TIMEOUT,
            in_flight: Arc::new(Mutex::new(None)),
            next_install_id: Arc::new(AtomicU64::new(1)),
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
    ///   streaming progress to every caller, safely surviving caller cancellation.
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

        let mut joined = self.join_or_start(pinned, options);
        let mut last_delivered: Option<InstallProgress> = None;

        let mut deliver = |progress: InstallProgress| {
            if last_delivered.as_ref() != Some(&progress) {
                last_delivered = Some(progress.clone());
                on_progress(progress);
            }
        };

        if let Some(progress) = joined.initial_progress.take() {
            deliver(progress);
        }

        let mut progress_open = true;
        loop {
            if let Some(result) = joined.result_rx.borrow().clone() {
                drain_remaining_progress(
                    &mut joined.progress_rx,
                    &joined.latest_progress,
                    &mut deliver,
                );
                return result;
            }
            tokio::select! {
                biased;
                received = joined.progress_rx.recv(), if progress_open => {
                    match received {
                        Ok(progress) => deliver(progress),
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            if let Some(latest) = joined
                                .latest_progress
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone()
                            {
                                deliver(latest);
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            progress_open = false;
                        }
                    }
                }
                changed = joined.result_rx.changed() => {
                    if changed.is_err() {
                        drain_remaining_progress(
                            &mut joined.progress_rx,
                            &joined.latest_progress,
                            &mut deliver,
                        );
                        return Err(InstallError::Io(
                            "in-flight preview browser installation exited unexpectedly"
                                .to_owned(),
                        ));
                    }
                }
            }
        }
    }

    fn join_or_start(&self, pinned: PinnedArchive, options: InstallOptions) -> JoinedInstall {
        let mut guard = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = guard.as_mut() {
            slot.waiters += 1;
            let id = slot.id;
            let progress_rx = slot.progress_tx.subscribe();
            let initial_progress = slot
                .latest_progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let latest_progress = Arc::clone(&slot.latest_progress);
            let result_rx = slot.result_rx.clone();
            return JoinedInstall {
                _guard: WaiterGuard {
                    state: Arc::clone(&self.in_flight),
                    id,
                },
                initial_progress,
                latest_progress,
                progress_rx,
                result_rx,
            };
        }

        let id = self.next_install_id.fetch_add(1, Ordering::Relaxed);
        let (progress_tx, progress_rx) = broadcast::channel(256);
        let latest_progress = Arc::new(Mutex::new(None));
        let (result_tx, result_rx) = watch::channel(None);

        let store = self.store.clone();
        let http = self.http.clone();
        let idle_timeout = self.download_idle_timeout;
        let state_for_task = Arc::clone(&self.in_flight);
        let latest_for_task = Arc::clone(&latest_progress);
        let tx_for_task = progress_tx.clone();

        let handle = tokio::spawn(async move {
            let _cleanup = TaskCleanupGuard {
                state: state_for_task,
                id,
            };
            let outcome = store
                .install_locked(&http, &pinned, options, idle_timeout, |progress| {
                    *latest_for_task.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(progress.clone());
                    let _ = tx_for_task.send(progress);
                })
                .await;
            drop(tx_for_task);
            drop(_cleanup);
            let _ = result_tx.send(Some(outcome));
        });

        *guard = Some(InFlightSlot {
            id,
            waiters: 1,
            latest_progress: Arc::clone(&latest_progress),
            progress_tx,
            result_rx: result_rx.clone(),
            task: handle.abort_handle(),
        });

        JoinedInstall {
            _guard: WaiterGuard {
                state: Arc::clone(&self.in_flight),
                id,
            },
            initial_progress: None,
            latest_progress,
            progress_rx,
            result_rx,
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

fn drain_remaining_progress(
    progress_rx: &mut broadcast::Receiver<InstallProgress>,
    latest_progress: &Mutex<Option<InstallProgress>>,
    deliver: &mut impl FnMut(InstallProgress),
) {
    let mut lagged = false;
    loop {
        match progress_rx.try_recv() {
            Ok(progress) => deliver(progress),
            Err(broadcast::error::TryRecvError::Lagged(_)) => {
                lagged = true;
            }
            Err(broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed) => {
                break;
            }
        }
    }
    if lagged
        && let Some(latest) = latest_progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    {
        deliver(latest);
    }
}
