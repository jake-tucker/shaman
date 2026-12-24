//! Windows Server WSL2 supervision engine, lazy wake gate, concurrent wake
//! coalescing, zero-wake `VmId` watcher, and non-destructive lifecycle/removal
//! semantics (Spec #1034 Section 7; ADR-0103; ADR-0104).

use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use tokio::{
    sync::{Notify, oneshot, watch},
    time::Instant,
};

use crate::{
    pairing::{PairingFailure, RemoteProbe, VmId},
    protocol::{RemoteStatus, SessionErrorCode, UnreachableReason},
    wsl::{
        host::{
            SpawnedWslAnchor, WslAnchor, WslAnchorExit, WslCommand, WslHost, WslHostError,
            WslHostStatus,
        },
        records::{WslDistroRecord, WslDistroStore},
    },
};

/// Per-distro in-memory wake-gate state tracked by [`WslSupervisor`] (ADR-0104).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WslWakeState {
    /// Fresh Windows Server start; not yet woken. Any first demand wakes it.
    Dormant,
    /// Anchor spawn and readiness check are currently in flight; concurrent
    /// callers coalesce onto this single spawn.
    Starting,
    /// Keepalive anchor (`shaman __wsl-keep`) is active and the WSL2 server is
    /// running.
    Running,
    /// Anchor exited abruptly (`wsl --shutdown`, `wsl --terminate`, or VM
    /// termination). Cached `VmId` cleared; passive background retries are
    /// suppressed; targeted or explicit user demand wakes it.
    ExternallyStopped,
    /// `__wsl-keep` exited with manual-stop status (`Manual stop` inside WSL2).
    /// Passive retries, `Everywhere`, Landing moves, and Broker calls are
    /// suppressed; only explicit user wake or manual WSL restart re-anchors it.
    ManuallyStopped,
    /// Distro is absent from `wsl.exe --list --verbose`. Never spawns
    /// `wsl.exe -d <missing>`; explicit retry re-checks the distro list first.
    Missing,
}

impl WslWakeState {
    /// Whether an anchor is currently running or being started for this distro.
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Starting)
    }

    /// Whether this stopped state requires the zero-wake watcher to detect
    /// manual WSL restarts over `AF_HYPERV`.
    pub const fn needs_watcher(self) -> bool {
        matches!(self, Self::ManuallyStopped | Self::ExternallyStopped)
    }
}

/// How strongly a caller is asking [`WslSupervisor`] to wake a configured WSL2
/// distro (ADR-0104).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WakeDemand {
    /// Passive / background demand: `Everywhere` Client catalog connect, 5s
    /// background SSE retries, `Everywhere` Broker listings (`origin:
    /// "everywhere"`), or passive remote health probes without `?wake=true`.
    ///
    /// Wakes `Dormant` only; suppresses `ExternallyStopped`, `ManuallyStopped`,
    /// and `Missing`.
    Passive,

    /// Targeted demand naming this specific Remote: moving the Landing to it,
    /// opening/prompting a Session on it, or a Sidekick/Broker tool naming this
    /// `origin` explicitly (excluding `origin: "everywhere"`).
    ///
    /// Wakes `Dormant` and `ExternallyStopped`; suppresses `ManuallyStopped`
    /// and `Missing`.
    Targeted,

    /// Explicit user wake intent: `"Try again"` on `[unreachable]`
    /// (`?wake=true`), `shaman wsl start`, or Start in WSL management.
    ///
    /// Wakes `Dormant`, `ExternallyStopped`, and `ManuallyStopped`, and
    /// re-checks `wsl.exe --list --verbose` on `Missing` (waking only if the
    /// distro has reappeared).
    ExplicitUser,
}

/// Builder-configurable timing constants for [`WslSupervisor`] and its
/// zero-wake `VmId` watcher. Tests inject millisecond-scale values so no test
/// waits out production delays.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WslSupervisorTimings {
    /// How often the zero-wake watcher polls `wsl.exe --list --running --quiet`
    /// while Windows has WSL serving enabled (with no active anchor) or any
    /// configured WSL2 distro is `ExternallyStopped` / `ManuallyStopped`.
    pub watcher_poll_interval: Duration,
    /// Maximum wait for a freshly spawned WSL2 anchor + Server to answer over
    /// `AF_HYPERV`.
    pub wake_timeout: Duration,
    /// Interval between readiness probes while waiting for a waking WSL2 Server.
    pub wake_poll_interval: Duration,
    /// Timeout for lightweight `AF_HYPERV` health probes run by the zero-wake
    /// watcher to detect a manually restarted WSL2 Server.
    pub probe_timeout: Duration,
}

impl Default for WslSupervisorTimings {
    fn default() -> Self {
        Self {
            watcher_poll_interval: Duration::from_secs(3),
            wake_timeout: Duration::from_secs(30),
            wake_poll_interval: Duration::from_millis(150),
            probe_timeout: Duration::from_secs(2),
        }
    }
}

impl WslSupervisorTimings {
    pub fn with_watcher_poll_interval(mut self, interval: Duration) -> Self {
        self.watcher_poll_interval = interval;
        self
    }

    pub fn with_wake_timeout(mut self, timeout: Duration) -> Self {
        self.wake_timeout = timeout;
        self
    }

    pub fn with_wake_poll_interval(mut self, interval: Duration) -> Self {
        self.wake_poll_interval = interval;
        self
    }

    pub fn with_probe_timeout(mut self, timeout: Duration) -> Self {
        self.probe_timeout = timeout;
        self
    }
}

/// Bridge connecting [`WslSupervisor`] to the Windows Server's Serving /
/// Redeemer layer (`ServingController` in production and integration tests, or
/// a lightweight in-memory fake in unit tests).
#[async_trait::async_trait]
pub trait WslServingBridge: Send + Sync {
    /// Whether Windows host-only WSL serving (`wsl-serving.json` enabled) is
    /// currently on.
    fn wsl_serving_enabled(&self) -> bool;

    /// The `VmId` currently bound on Windows's `WslTransport`, if any.
    fn current_vm_id(&self) -> Option<VmId>;

    /// Updates Windows's `WslTransport` `VmId` and re-binds the `AF_HYPERV`
    /// host listener when WSL serving is active.
    async fn rebind_wsl_vm_id(&self, vm_id: Option<VmId>) -> Result<()>;

    /// Probes paired Remote `remote_name` directly over the Pairing transport
    /// (bypassing the WSL wake gate), returning attempt-scoped probe facts so
    /// wake supervision can fail fast on a rotated distro key without marking
    /// the paired Remote revoked.
    async fn probe_remote_direct(
        &self,
        remote_name: &str,
    ) -> std::result::Result<RemoteProbe, PairingFailure>;
}

#[async_trait::async_trait]
impl WslServingBridge for crate::serving::ServingController {
    fn wsl_serving_enabled(&self) -> bool {
        self.is_serving() && self.wsl_serving_enabled()
    }

    fn current_vm_id(&self) -> Option<VmId> {
        self.redeemer().wsl_transport().current_vm_id()
    }

    async fn rebind_wsl_vm_id(&self, vm_id: Option<VmId>) -> Result<()> {
        self.rebind_wsl_vm_id(vm_id).await
    }

    async fn probe_remote_direct(
        &self,
        remote_name: &str,
    ) -> std::result::Result<RemoteProbe, PairingFailure> {
        self.redeemer().probe_remote_with_facts(remote_name).await
    }
}

/// Cloneable error summary broadcast to all callers coalesced onto one
/// in-flight wake attempt.
#[derive(Clone, Debug)]
pub struct WslWakeError {
    pub code: SessionErrorCode,
    pub message: String,
    pub unreachable: Option<UnreachableReason>,
    /// True when the WSL2 distro answered over the WSL transport with a
    /// different identity key than its paired pin (e.g. recreated distro).
    /// Callers keep the pairing `Unavailable` (never `Revoked`) and surface
    /// ADR-0104 guidance.
    pub key_mismatch: bool,
}

impl WslWakeError {
    fn unreachable(reason: UnreachableReason, message: impl Into<String>) -> Self {
        Self {
            code: SessionErrorCode::PairingConnectionFailed,
            message: message.into(),
            unreachable: Some(reason),
            key_mismatch: false,
        }
    }

    fn connection_failed(message: impl Into<String>) -> Self {
        Self {
            code: SessionErrorCode::PairingConnectionFailed,
            message: message.into(),
            unreachable: None,
            key_mismatch: false,
        }
    }

    fn key_mismatch(message: impl Into<String>) -> Self {
        Self {
            code: SessionErrorCode::PairingConnectionFailed,
            message: message.into(),
            unreachable: None,
            key_mismatch: true,
        }
    }

    fn auth_failed(message: impl Into<String>) -> Self {
        Self {
            code: SessionErrorCode::PairingAuthenticationFailed,
            message: message.into(),
            unreachable: None,
            key_mismatch: false,
        }
    }

    /// Converts this wake error into a [`PairingFailure`] for HTTP proxy
    /// responses. A key mismatch always maps to `PairingConnectionFailed` so
    /// Clients preserve the pairing and display ADR-0104 guidance instead of
    /// marking the Remote revoked.
    pub fn into_pairing_failure(self) -> PairingFailure {
        let mut failure = PairingFailure::new(self.code, self.message);
        failure.unreachable = self.unreachable;
        failure
    }
}

enum WakeFailureReason {
    None,
    BinaryMissing(String),
    KeyMismatch(String),
}

type WakeOutcome = std::result::Result<(), WslWakeError>;

struct DistroEntry {
    state: WslWakeState,
    generation: u64,
    anchor: Option<Box<dyn WslAnchor>>,
    in_flight: Option<watch::Receiver<Option<WakeOutcome>>>,
    binary_missing: Option<String>,
    key_mismatch: Option<String>,
}

impl DistroEntry {
    fn new(state: WslWakeState) -> Self {
        Self {
            state,
            generation: 0,
            anchor: None,
            in_flight: None,
            binary_missing: None,
            key_mismatch: None,
        }
    }

    /// Transitions this entry to [`WslWakeState::Starting`], bumping its
    /// generation and installing a coalescing `in_flight` watch channel.
    fn begin_start(
        &mut self,
        previous_state: WslWakeState,
    ) -> (
        u64,
        WslWakeState,
        watch::Sender<Option<WakeOutcome>>,
        watch::Receiver<Option<WakeOutcome>>,
    ) {
        let (tx, rx) = watch::channel(None);
        self.generation = self.generation.wrapping_add(1);
        self.state = WslWakeState::Starting;
        self.in_flight = Some(rx.clone());
        (self.generation, previous_state, tx, rx)
    }
}

struct Inner {
    channel: String,
    records: WslDistroStore,
    host: Arc<dyn WslHost>,
    bridge: Arc<dyn WslServingBridge>,
    timings: WslSupervisorTimings,
    entries: StdMutex<HashMap<String, DistroEntry>>,
    state_changes: watch::Sender<u64>,
    watcher_saw_running: AtomicBool,
    watcher_notify: Notify,
    watcher_task: StdMutex<Option<tokio::task::JoinHandle<()>>>,
}

/// Windows Server WSL2 supervisor: owns per-distro lazy wake gating,
/// concurrent wake coalescing, keepalive anchor tracking, the zero-wake `VmId`
/// watcher, and non-destructive shutdown / Remote removal semantics.
#[derive(Clone)]
pub struct WslSupervisor {
    inner: Arc<Inner>,
}

impl WslSupervisor {
    /// Creates a new supervisor for `channel`, loading channel-local WSL distro
    /// records from `data_dir/wsl-distros.json`.
    ///
    /// Every persisted distro starts in [`WslWakeState::Dormant`]; this
    /// constructor never spawns `wsl.exe` or boots WSL2 eagerly.
    pub fn new(
        channel: impl Into<String>,
        data_dir: &Path,
        host: Arc<dyn WslHost>,
        bridge: Arc<dyn WslServingBridge>,
        timings: WslSupervisorTimings,
    ) -> Result<Self> {
        let records = WslDistroStore::load(data_dir)?;
        let mut entries = HashMap::new();
        for record in records.list() {
            entries.insert(record.distro, DistroEntry::new(WslWakeState::Dormant));
        }
        Ok(Self {
            inner: Arc::new(Inner {
                channel: channel.into(),
                records,
                host,
                bridge,
                timings,
                entries: StdMutex::new(entries),
                state_changes: watch::channel(0).0,
                watcher_saw_running: AtomicBool::new(false),
                watcher_notify: Notify::new(),
                watcher_task: StdMutex::new(None),
            }),
        })
    }

    /// Channel-local WSL distro record store.
    pub fn records(&self) -> &WslDistroStore {
        &self.inner.records
    }

    /// Injectable WSL host shim owned by this supervisor.
    pub fn host(&self) -> &Arc<dyn WslHost> {
        &self.inner.host
    }

    /// Current in-memory wake-gate state for `distro`, if configured.
    pub fn wake_state(&self, distro: &str) -> Option<WslWakeState> {
        self.inner
            .entries
            .lock()
            .expect("WSL supervisor lock is not poisoned")
            .get(distro)
            .map(|entry| entry.state)
    }

    /// If the last wake attempt for `distro` detected that its recorded Linux
    /// executable is missing (e.g. distro recreated under the same name),
    /// returns the detail message.
    pub fn binary_missing(&self, distro: &str) -> Option<String> {
        self.inner
            .entries
            .lock()
            .expect("WSL supervisor lock is not poisoned")
            .get(distro)
            .and_then(|entry| entry.binary_missing.clone())
    }

    /// If the last wake attempt for `distro` observed a different identity key
    /// than its paired pin (e.g. distro recreated with a fresh key), returns
    /// the detail message.
    pub fn key_mismatch(&self, distro: &str) -> Option<String> {
        self.inner
            .entries
            .lock()
            .expect("WSL supervisor lock is not poisoned")
            .get(distro)
            .and_then(|entry| entry.key_mismatch.clone())
    }

    /// Registers or updates a configured WSL2 distro record in channel-local
    /// storage and initializes its wake-gate state if not already tracked.
    pub fn register_distro(
        &self,
        record: WslDistroRecord,
        initial_state: WslWakeState,
    ) -> Result<()> {
        let distro = record.distro.clone();
        self.inner.records.upsert(record)?;
        {
            let mut entries = self
                .inner
                .entries
                .lock()
                .expect("WSL supervisor lock is not poisoned");
            entries
                .entry(distro)
                .or_insert_with(|| DistroEntry::new(initial_state));
        }
        self.notify_watcher();
        Ok(())
    }

    /// Records a newly bootstrapped WSL2 distro whose keepalive anchor is
    /// already running and installs its exit monitor.
    pub async fn attach_running_distro(
        &self,
        record: WslDistroRecord,
        anchor: SpawnedWslAnchor,
        vm_id: Option<VmId>,
    ) -> Result<()> {
        let distro = record.distro.clone();
        self.inner.records.upsert(record)?;
        if let Some(vm_id) = vm_id {
            let _ = self.inner.bridge.rebind_wsl_vm_id(Some(vm_id)).await;
        }
        let (previous_anchor, generation) = {
            let mut entries = self
                .inner
                .entries
                .lock()
                .expect("WSL supervisor lock is not poisoned");
            let entry = entries
                .entry(distro.clone())
                .or_insert_with(|| DistroEntry::new(WslWakeState::Running));
            entry.generation = entry.generation.wrapping_add(1);
            entry.state = WslWakeState::Running;
            entry.binary_missing = None;
            entry.key_mismatch = None;
            entry.in_flight = None;
            let prev = entry.anchor.replace(anchor.handle);
            (prev, entry.generation)
        };
        if let Some(prev) = previous_anchor {
            prev.kill().await;
        }
        self.spawn_anchor_exit_monitor(distro, generation, anchor.exited);
        self.notify_watcher();
        Ok(())
    }

    /// Subscribes to supervisor wake-gate / record change notifications.
    pub fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.inner.state_changes.subscribe()
    }

    /// Notifies subscribers (such as `WslService`) that wake-gate or record
    /// state changed without necessarily poking the zero-wake watcher.
    fn notify_state_change(&self) {
        self.inner
            .state_changes
            .send_modify(|rev| *rev = rev.wrapping_add(1));
    }

    /// Wakes the zero-wake `VmId` watcher so it re-evaluates whether polling is
    /// needed (e.g. after Windows enables host-only WSL serving).
    pub fn notify_watcher(&self) {
        self.notify_state_change();
        self.inner.watcher_notify.notify_one();
    }

    /// Starts the zero-wake `VmId` watcher task, stopping when `shutdown`
    /// becomes `true`.
    pub fn spawn_watcher(&self, mut shutdown: watch::Receiver<bool>) {
        if !self.inner.host.is_supported() {
            return;
        }
        let supervisor = self.clone();
        let handle = tokio::spawn(async move {
            loop {
                if *shutdown.borrow() {
                    return;
                }
                if !supervisor.watcher_should_poll() {
                    tokio::select! {
                        changed = shutdown.changed() => {
                            if changed.is_err() || *shutdown.borrow() {
                                return;
                            }
                        }
                        _ = supervisor.inner.watcher_notify.notified() => {}
                    }
                    continue;
                }
                supervisor.run_watcher_tick().await;
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            return;
                        }
                    }
                    _ = tokio::time::sleep(supervisor.inner.timings.watcher_poll_interval) => {}
                    _ = supervisor.inner.watcher_notify.notified() => {}
                }
            }
        });
        let previous = self
            .inner
            .watcher_task
            .lock()
            .expect("WSL watcher task lock is not poisoned")
            .replace(handle);
        if let Some(prev) = previous {
            prev.abort();
        }
    }

    /// Enforces the per-distro wake gate before contacting paired Remote
    /// `remote_name`. Non-WSL Remotes pass through immediately with `Ok(())`.
    pub async fn ensure_remote_ready(
        &self,
        remote_name: &str,
        demand: WakeDemand,
    ) -> std::result::Result<(), WslWakeError> {
        let Some(record) = self.inner.records.by_remote(remote_name) else {
            return Ok(());
        };
        self.ensure_record_ready(record, demand).await
    }

    /// Enforces the wake gate / triggers a wake directly by WSL distro name
    /// (used by explicit start actions such as `shaman wsl start`).
    pub async fn wake_distro(
        &self,
        distro: &str,
        demand: WakeDemand,
    ) -> std::result::Result<(), WslWakeError> {
        let Some(record) = self.inner.records.by_distro(distro) else {
            return Err(WslWakeError {
                code: SessionErrorCode::RemoteNotFound,
                message: format!("WSL2 distro `{distro}` is not configured"),
                unreachable: None,
                key_mismatch: false,
            });
        };
        self.ensure_record_ready(record, demand).await
    }

    /// Non-destructive disconnect after a Remote has been removed from Windows:
    /// terminates only the `wsl.exe` anchor, deletes Windows's channel-local
    /// `WslDistroRecord`, and leaves the Linux binary, Sessions/DB, identity
    /// key, WSL listener state, and any reverse `WSL2 → Windows` pairing intact.
    pub async fn on_remote_removed(&self, remote_name: &str) -> Result<Option<WslDistroRecord>> {
        let removed = self.inner.records.remove_by_remote(remote_name)?;
        let Some(record) = removed else {
            return Ok(None);
        };
        let (anchor, had_other_active) = {
            let mut entries = self
                .inner
                .entries
                .lock()
                .expect("WSL supervisor lock is not poisoned");
            let anchor = entries.remove(&record.distro).and_then(|mut entry| {
                entry.generation = entry.generation.wrapping_add(1);
                entry.anchor.take()
            });
            let has_other_active = entries.values().any(|entry| entry.state.is_active());
            (anchor, has_other_active)
        };
        if let Some(anchor) = anchor {
            anchor.kill().await;
        }
        if !had_other_active && !self.inner.bridge.wsl_serving_enabled() {
            let _ = self.inner.bridge.rebind_wsl_vm_id(None).await;
        }
        self.notify_watcher();
        Ok(Some(record))
    }

    /// Keeps Windows's channel-local WSL distro record in sync when a paired
    /// WSL Remote is renamed.
    pub fn on_remote_renamed(&self, old_name: &str, new_name: &str) -> Result<bool> {
        let renamed = self.inner.records.rename_remote(old_name, new_name)?;
        if renamed {
            self.notify_watcher();
        }
        Ok(renamed)
    }

    /// Clears every channel-local WSL distro record and terminates all anchors
    /// when Windows's identity key reset forgets every Remote.
    pub async fn on_all_remotes_forgotten(&self) -> Result<()> {
        let _ = self.inner.records.clear()?;
        let anchors: Vec<Box<dyn WslAnchor>> = {
            let mut entries = self
                .inner
                .entries
                .lock()
                .expect("WSL supervisor lock is not poisoned");
            entries
                .drain()
                .filter_map(|(_, mut entry)| entry.anchor.take())
                .collect()
        };
        for anchor in anchors {
            anchor.kill().await;
        }
        self.notify_watcher();
        Ok(())
    }

    /// Non-destructive Windows Server shutdown / `Restart` / `shaman update`:
    /// stops the watcher and drops only the `wsl.exe` anchors and Job Object.
    /// **Never** sends `Manual stop` into WSL2 and preserves all persisted
    /// distro records and pairings.
    pub async fn shutdown(&self) {
        if let Some(task) = self
            .inner
            .watcher_task
            .lock()
            .expect("WSL watcher task lock is not poisoned")
            .take()
        {
            task.abort();
        }
        let anchors: Vec<Box<dyn WslAnchor>> = {
            let mut entries = self
                .inner
                .entries
                .lock()
                .expect("WSL supervisor lock is not poisoned");
            entries
                .values_mut()
                .filter_map(|entry| {
                    entry.generation = entry.generation.wrapping_add(1);
                    entry.in_flight = None;
                    entry.anchor.take()
                })
                .collect()
        };
        for anchor in anchors {
            anchor.kill().await;
        }
        self.inner.host.release_all_anchors();
    }

    async fn ensure_record_ready(
        &self,
        record: WslDistroRecord,
        demand: WakeDemand,
    ) -> std::result::Result<(), WslWakeError> {
        enum Action {
            Ready,
            Wait(watch::Receiver<Option<WakeOutcome>>),
            Start {
                generation: u64,
                previous_state: WslWakeState,
                tx: watch::Sender<Option<WakeOutcome>>,
                rx: watch::Receiver<Option<WakeOutcome>>,
            },
            Suppress(WslWakeError),
        }

        let action = {
            let mut entries = self
                .inner
                .entries
                .lock()
                .expect("WSL supervisor lock is not poisoned");
            let entry = entries
                .entry(record.distro.clone())
                .or_insert_with(|| DistroEntry::new(WslWakeState::Dormant));
            match entry.state {
                WslWakeState::Running => Action::Ready,
                WslWakeState::Starting => {
                    if let Some(rx) = entry.in_flight.clone() {
                        Action::Wait(rx)
                    } else {
                        // Defensive fallback; `Starting` always holds `in_flight`.
                        let (generation, previous_state, tx, rx) =
                            entry.begin_start(WslWakeState::Dormant);
                        Action::Start {
                            generation,
                            previous_state,
                            tx,
                            rx,
                        }
                    }
                }
                WslWakeState::Dormant => {
                    let (generation, previous_state, tx, rx) =
                        entry.begin_start(WslWakeState::Dormant);
                    Action::Start {
                        generation,
                        previous_state,
                        tx,
                        rx,
                    }
                }
                WslWakeState::ExternallyStopped => match demand {
                    WakeDemand::Passive => Action::Suppress(WslWakeError::unreachable(
                        UnreachableReason::WslDistroStopped {
                            distro: record.distro.clone(),
                        },
                        format!("WSL2 distro `{}` is stopped", record.distro),
                    )),
                    WakeDemand::Targeted | WakeDemand::ExplicitUser => {
                        let (generation, previous_state, tx, rx) =
                            entry.begin_start(WslWakeState::ExternallyStopped);
                        Action::Start {
                            generation,
                            previous_state,
                            tx,
                            rx,
                        }
                    }
                },
                WslWakeState::ManuallyStopped => match demand {
                    WakeDemand::Passive | WakeDemand::Targeted => {
                        Action::Suppress(WslWakeError::unreachable(
                            UnreachableReason::WslServerStopped {
                                distro: record.distro.clone(),
                            },
                            format!(
                                "Shaman server inside WSL2 distro `{}` was manually stopped",
                                record.distro
                            ),
                        ))
                    }
                    WakeDemand::ExplicitUser => {
                        let (generation, previous_state, tx, rx) =
                            entry.begin_start(WslWakeState::ManuallyStopped);
                        Action::Start {
                            generation,
                            previous_state,
                            tx,
                            rx,
                        }
                    }
                },
                WslWakeState::Missing => match demand {
                    WakeDemand::Passive | WakeDemand::Targeted => {
                        Action::Suppress(WslWakeError::unreachable(
                            UnreachableReason::WslDistroMissing {
                                distro: record.distro.clone(),
                            },
                            format!("WSL2 distro `{}` was not found", record.distro),
                        ))
                    }
                    WakeDemand::ExplicitUser => {
                        let (generation, previous_state, tx, rx) =
                            entry.begin_start(WslWakeState::Missing);
                        Action::Start {
                            generation,
                            previous_state,
                            tx,
                            rx,
                        }
                    }
                },
            }
        };

        match action {
            Action::Ready => Ok(()),
            Action::Suppress(error) => Err(error),
            Action::Wait(mut rx) => wait_for_in_flight(&mut rx).await,
            Action::Start {
                generation,
                previous_state,
                tx,
                mut rx,
            } => {
                // Run the wake on a dedicated task so dropping one caller's
                // HTTP future cannot abort an in-flight wake shared by
                // coalesced callers or leave `Starting` stuck.
                let supervisor = self.clone();
                tokio::spawn(async move {
                    let outcome = supervisor
                        .perform_wake(record, generation, previous_state)
                        .await;
                    let _ = tx.send(Some(outcome));
                });
                wait_for_in_flight(&mut rx).await
            }
        }
    }

    async fn perform_wake(
        &self,
        record: WslDistroRecord,
        generation: u64,
        previous_state: WslWakeState,
    ) -> WakeOutcome {
        // 1. Verify host WSL availability (zero-wake).
        match self.inner.host.host_status().await {
            WslHostStatus::Ready { .. } => {}
            WslHostStatus::NotInstalled { detail } | WslHostStatus::LegacyInbox { detail } => {
                self.finish_wake_failure(
                    &record.distro,
                    generation,
                    previous_state,
                    WakeFailureReason::None,
                );
                return Err(WslWakeError::unreachable(
                    UnreachableReason::WslUnavailable {
                        detail: detail.clone(),
                    },
                    format!("WSL2 is unavailable: {detail}"),
                ));
            }
            WslHostStatus::Unsupported => {
                let detail = "WSL2 is only supported on Windows".to_owned();
                self.finish_wake_failure(
                    &record.distro,
                    generation,
                    previous_state,
                    WakeFailureReason::None,
                );
                return Err(WslWakeError::unreachable(
                    UnreachableReason::WslUnavailable {
                        detail: detail.clone(),
                    },
                    detail,
                ));
            }
        }

        // 2. Verify distro exists and is WSL2 before ever spawning `wsl.exe -d <distro>`.
        let distros = match self.inner.host.list_distros().await {
            Ok(distros) => distros,
            Err(WslHostError::Unavailable(detail)) => {
                self.finish_wake_failure(
                    &record.distro,
                    generation,
                    previous_state,
                    WakeFailureReason::None,
                );
                return Err(WslWakeError::unreachable(
                    UnreachableReason::WslUnavailable {
                        detail: detail.clone(),
                    },
                    format!("WSL2 is unavailable: {detail}"),
                ));
            }
            Err(error) => {
                let detail = error.to_string();
                self.finish_wake_failure(
                    &record.distro,
                    generation,
                    previous_state,
                    WakeFailureReason::None,
                );
                return Err(WslWakeError::unreachable(
                    UnreachableReason::WslUnavailable {
                        detail: detail.clone(),
                    },
                    detail,
                ));
            }
        };

        let Some(info) = distros.iter().find(|info| info.name == record.distro) else {
            self.finish_wake_failure(
                &record.distro,
                generation,
                WslWakeState::Missing,
                WakeFailureReason::None,
            );
            return Err(WslWakeError::unreachable(
                UnreachableReason::WslDistroMissing {
                    distro: record.distro.clone(),
                },
                format!("WSL2 distro `{}` was not found", record.distro),
            ));
        };

        if !info.is_wsl2() {
            let detail = format!(
                "WSL distro `{}` is version {}; run `wsl --set-version {} 2`",
                record.distro, info.version, record.distro
            );
            self.finish_wake_failure(
                &record.distro,
                generation,
                previous_state,
                WakeFailureReason::None,
            );
            return Err(WslWakeError::unreachable(
                UnreachableReason::WslUnavailable {
                    detail: detail.clone(),
                },
                detail,
            ));
        }

        if !self.is_current_generation(&record.distro, generation) {
            return Err(WslWakeError::connection_failed(format!(
                "WSL2 wake for `{}` was superseded",
                record.distro
            )));
        }

        // 3. Launch the hidden `wsl.exe ... <recorded_shaman_path> __wsl-keep` anchor.
        let spawned = match self
            .inner
            .host
            .spawn_anchor(
                &record.distro,
                &record.linux_executable,
                &self.inner.channel,
            )
            .await
        {
            Ok(spawned) => spawned,
            Err(WslHostError::DistroNotFound(_)) => {
                self.finish_wake_failure(
                    &record.distro,
                    generation,
                    WslWakeState::Missing,
                    WakeFailureReason::None,
                );
                return Err(WslWakeError::unreachable(
                    UnreachableReason::WslDistroMissing {
                        distro: record.distro.clone(),
                    },
                    format!("WSL2 distro `{}` was not found", record.distro),
                ));
            }
            Err(WslHostError::Unavailable(detail)) => {
                self.finish_wake_failure(
                    &record.distro,
                    generation,
                    previous_state,
                    WakeFailureReason::None,
                );
                return Err(WslWakeError::unreachable(
                    UnreachableReason::WslUnavailable {
                        detail: detail.clone(),
                    },
                    format!("WSL2 is unavailable: {detail}"),
                ));
            }
            Err(WslHostError::BinaryMissing {
                distro,
                executable,
                detail,
            }) => {
                let message = format!(
                    "Shaman binary `{executable}` was not found inside WSL2 distro `{distro}` ({detail}). Remove the remote and set up `{distro}` again."
                );
                self.finish_wake_failure(
                    &record.distro,
                    generation,
                    WslWakeState::ExternallyStopped,
                    WakeFailureReason::BinaryMissing(message.clone()),
                );
                return Err(WslWakeError::connection_failed(message));
            }
            Err(WslHostError::CommandFailed(detail)) => {
                self.finish_wake_failure(
                    &record.distro,
                    generation,
                    WslWakeState::ExternallyStopped,
                    WakeFailureReason::None,
                );
                return Err(WslWakeError::connection_failed(detail));
            }
        };

        let SpawnedWslAnchor { handle, mut exited } = spawned;

        // Install the anchor handle if this generation is still active;
        // otherwise kill immediately so a concurrent removal never leaks it.
        if !self.install_anchor(&record.distro, generation, handle) {
            // `install_anchor` returned false -> generation was superseded;
            // we must drop/kill the newly spawned anchor. (Handled inside install_anchor.)
            return Err(WslWakeError::connection_failed(format!(
                "WSL2 wake for `{}` was superseded",
                record.distro
            )));
        }

        // 4. Query `wslinfo --vm-id` and update Windows's `WslTransport` /
        //    `AF_HYPERV` listener, racing against early anchor exit.
        let deadline = Instant::now() + self.inner.timings.wake_timeout;
        let vm_id_result = loop {
            let query = self.inner.host.query_vm_id(&record.distro);
            tokio::select! {
                exit = &mut exited => {
                    return self.handle_early_anchor_exit(&record, generation, exit).await;
                }
                result = query => {
                    match result {
                        Ok(vm_id) => break Ok(vm_id),
                        Err(error) if Instant::now() < deadline => {
                            let sleep = tokio::time::sleep(self.inner.timings.wake_poll_interval);
                            tokio::select! {
                                exit = &mut exited => {
                                    return self.handle_early_anchor_exit(&record, generation, exit).await;
                                }
                                _ = sleep => {}
                            }
                            let _ = error;
                        }
                        Err(error) => break Err(error),
                    }
                }
            }
        };

        match vm_id_result {
            Ok(vm_id) => {
                if self.inner.bridge.current_vm_id() != Some(vm_id) {
                    let _ = self.inner.bridge.rebind_wsl_vm_id(Some(vm_id)).await;
                }
            }
            Err(error) => {
                self.kill_anchor_and_fail(
                    &record.distro,
                    generation,
                    WslWakeState::ExternallyStopped,
                    WakeFailureReason::None,
                )
                .await;
                return Err(WslWakeError::unreachable(
                    UnreachableReason::WslUnavailable {
                        detail: error.to_string(),
                    },
                    format!("Could not read WSL2 VM id for `{}`: {error}", record.distro),
                ));
            }
        }

        // 5. Wait for the WSL2 Server to answer over `AF_HYPERV`, racing
        //    against anchor exit and `wake_timeout`.
        loop {
            if !self.is_current_generation(&record.distro, generation) {
                return Err(WslWakeError::connection_failed(format!(
                    "WSL2 wake for `{}` was superseded",
                    record.distro
                )));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.kill_anchor_and_fail(
                    &record.distro,
                    generation,
                    WslWakeState::ExternallyStopped,
                    WakeFailureReason::None,
                )
                .await;
                self.clear_vm_id_if_no_active_anchor().await;
                return Err(WslWakeError::unreachable(
                    UnreachableReason::WslDistroStopped {
                        distro: record.distro.clone(),
                    },
                    format!(
                        "Timed out waiting for Shaman server inside WSL2 distro `{}` to answer",
                        record.distro
                    ),
                ));
            }

            let probe = tokio::time::timeout(
                remaining,
                self.inner.bridge.probe_remote_direct(&record.remote_name),
            );
            let probe_result = tokio::select! {
                exit = &mut exited => {
                    return self.handle_early_anchor_exit(&record, generation, exit).await;
                }
                result = probe => result,
            };

            match probe_result {
                Ok(Ok(probe)) if probe.wrong_pin_on_wsl => {
                    // The WSL2 distro presented a different identity key than
                    // the paired pin (e.g. recreated distro). Fail fast with
                    // ADR-0104 guidance without auto-trusting the rotated key
                    // and without marking the paired Remote revoked.
                    let detail = format!(
                        "WSL2 distro `{}` presented a different identity key than the paired fingerprint. Remove the remote and set up `{}` again.",
                        record.distro, record.distro
                    );
                    self.kill_anchor_and_fail(
                        &record.distro,
                        generation,
                        WslWakeState::ExternallyStopped,
                        WakeFailureReason::KeyMismatch(detail.clone()),
                    )
                    .await;
                    return Err(WslWakeError::key_mismatch(detail));
                }
                Ok(Ok(probe)) => match probe.health.status {
                    RemoteStatus::Available | RemoteStatus::Behind | RemoteStatus::Ahead => {
                        self.mark_running(&record.distro, generation);
                        self.spawn_anchor_exit_monitor(record.distro.clone(), generation, exited);
                        return Ok(());
                    }
                    RemoteStatus::Revoked => {
                        // Authenticated revocation from the pinned WSL2 Server.
                        self.kill_anchor_and_fail(
                            &record.distro,
                            generation,
                            WslWakeState::ExternallyStopped,
                            WakeFailureReason::None,
                        )
                        .await;
                        return Err(WslWakeError::auth_failed(format!(
                            "WSL2 distro `{}` removed this pairing. Remove the remote and set up `{}` again.",
                            record.distro, record.distro
                        )));
                    }
                    RemoteStatus::Unavailable => {
                        // WSL2 Server is still starting; retry until deadline.
                    }
                },
                Ok(Err(error)) if error.code == SessionErrorCode::PairingAuthenticationFailed => {
                    self.kill_anchor_and_fail(
                        &record.distro,
                        generation,
                        WslWakeState::ExternallyStopped,
                        WakeFailureReason::None,
                    )
                    .await;
                    return Err(WslWakeError::auth_failed(error.message));
                }
                Ok(Err(error)) if error.code == SessionErrorCode::RemoteNotFound => {
                    self.kill_anchor_and_fail(
                        &record.distro,
                        generation,
                        WslWakeState::ExternallyStopped,
                        WakeFailureReason::None,
                    )
                    .await;
                    return Err(WslWakeError {
                        code: error.code,
                        message: error.message,
                        unreachable: None,
                        key_mismatch: false,
                    });
                }
                Ok(Err(_)) | Err(_) => {
                    // Still booting or timeout reached (checked at top of loop).
                }
            }

            let sleep_for = self
                .inner
                .timings
                .wake_poll_interval
                .min(deadline.saturating_duration_since(Instant::now()));
            if sleep_for.is_zero() {
                continue;
            }
            tokio::select! {
                exit = &mut exited => {
                    return self.handle_early_anchor_exit(&record, generation, exit).await;
                }
                _ = tokio::time::sleep(sleep_for) => {}
            }
        }
    }

    async fn handle_early_anchor_exit(
        &self,
        record: &WslDistroRecord,
        generation: u64,
        exit: std::result::Result<WslAnchorExit, oneshot::error::RecvError>,
    ) -> WakeOutcome {
        match exit {
            Ok(WslAnchorExit::ManualStop) => {
                self.finish_wake_failure(
                    &record.distro,
                    generation,
                    WslWakeState::ManuallyStopped,
                    WakeFailureReason::None,
                );
                Err(WslWakeError::unreachable(
                    UnreachableReason::WslServerStopped {
                        distro: record.distro.clone(),
                    },
                    format!(
                        "Shaman server inside WSL2 distro `{}` was manually stopped",
                        record.distro
                    ),
                ))
            }
            Ok(WslAnchorExit::TerminatedBySupervisor) => {
                self.finish_wake_failure(
                    &record.distro,
                    generation,
                    WslWakeState::ExternallyStopped,
                    WakeFailureReason::None,
                );
                Err(WslWakeError::connection_failed(format!(
                    "WSL2 anchor for `{}` was stopped",
                    record.distro
                )))
            }
            other => {
                let detail = match other {
                    Ok(WslAnchorExit::Abrupt { detail, .. }) => detail,
                    _ => None,
                };
                // Check whether the distro vanished or its recorded binary is
                // missing (e.g. distro unregistered or recreated under the same
                // name) without ever silently reinstalling.
                if let Ok(distros) = self.inner.host.list_distros().await
                    && !distros.iter().any(|info| info.name == record.distro)
                {
                    self.finish_wake_failure(
                        &record.distro,
                        generation,
                        WslWakeState::Missing,
                        WakeFailureReason::None,
                    );
                    self.clear_vm_id_if_no_active_anchor().await;
                    return Err(WslWakeError::unreachable(
                        UnreachableReason::WslDistroMissing {
                            distro: record.distro.clone(),
                        },
                        format!("WSL2 distro `{}` was not found", record.distro),
                    ));
                }

                // Only probe `test -x <recorded_shaman_path>` when a zero-wake
                // check confirms the distro is still running, so an abrupt stop
                // (`wsl --shutdown` / `wsl --terminate` mid-wake) never reboots
                // the stopped VM or falsely records `BinaryMissing`.
                let distro_still_running = self
                    .inner
                    .host
                    .list_running_distros()
                    .await
                    .is_ok_and(|running| running.iter().any(|name| name == &record.distro));
                if distro_still_running {
                    let check = self
                        .inner
                        .host
                        .run_command(WslCommand::exec(
                            &record.distro,
                            "test",
                            ["-x", &record.linux_executable],
                        ))
                        .await;
                    if let Ok(output) = check
                        && output.exit_code == Some(1)
                    {
                        let message = format!(
                            "Shaman binary `{}` was not found inside WSL2 distro `{}`. Remove the remote and set up `{}` again.",
                            record.linux_executable, record.distro, record.distro
                        );
                        self.finish_wake_failure(
                            &record.distro,
                            generation,
                            WslWakeState::ExternallyStopped,
                            WakeFailureReason::BinaryMissing(message.clone()),
                        );
                        return Err(WslWakeError::connection_failed(message));
                    }
                }

                self.finish_wake_failure(
                    &record.distro,
                    generation,
                    WslWakeState::ExternallyStopped,
                    WakeFailureReason::None,
                );
                self.clear_vm_id_if_no_active_anchor().await;
                let suffix = detail
                    .as_deref()
                    .filter(|text| !text.is_empty())
                    .map(|text| format!(" ({text})"))
                    .unwrap_or_default();
                Err(WslWakeError::unreachable(
                    UnreachableReason::WslDistroStopped {
                        distro: record.distro.clone(),
                    },
                    format!("WSL2 distro `{}` stopped{suffix}", record.distro),
                ))
            }
        }
    }

    fn install_anchor(&self, distro: &str, generation: u64, handle: Box<dyn WslAnchor>) -> bool {
        let superseded = {
            let mut entries = self
                .inner
                .entries
                .lock()
                .expect("WSL supervisor lock is not poisoned");
            match entries.get_mut(distro) {
                Some(entry) if entry.generation == generation => {
                    entry.anchor = Some(handle);
                    return true;
                }
                _ => handle,
            }
        };
        tokio::spawn(async move {
            superseded.kill().await;
        });
        false
    }

    fn is_current_generation(&self, distro: &str, generation: u64) -> bool {
        self.inner
            .entries
            .lock()
            .expect("WSL supervisor lock is not poisoned")
            .get(distro)
            .is_some_and(|entry| entry.generation == generation)
    }

    fn mark_running(&self, distro: &str, generation: u64) {
        let updated = {
            let mut entries = self
                .inner
                .entries
                .lock()
                .expect("WSL supervisor lock is not poisoned");
            if let Some(entry) = entries.get_mut(distro)
                && entry.generation == generation
            {
                entry.state = WslWakeState::Running;
                entry.in_flight = None;
                entry.binary_missing = None;
                entry.key_mismatch = None;
                true
            } else {
                false
            }
        };
        if updated {
            self.notify_state_change();
        }
    }

    fn finish_wake_failure(
        &self,
        distro: &str,
        generation: u64,
        next_state: WslWakeState,
        reason: WakeFailureReason,
    ) {
        let (binary_missing, key_mismatch) = match reason {
            WakeFailureReason::None => (None, None),
            WakeFailureReason::BinaryMissing(detail) => (Some(detail), None),
            WakeFailureReason::KeyMismatch(detail) => (None, Some(detail)),
        };
        let mut entries = self
            .inner
            .entries
            .lock()
            .expect("WSL supervisor lock is not poisoned");
        if let Some(entry) = entries.get_mut(distro)
            && entry.generation == generation
        {
            entry.state = next_state;
            entry.in_flight = None;
            entry.anchor = None;
            entry.binary_missing = binary_missing;
            entry.key_mismatch = key_mismatch;
        }
        drop(entries);
        self.notify_watcher();
    }

    async fn kill_anchor_and_fail(
        &self,
        distro: &str,
        generation: u64,
        next_state: WslWakeState,
        reason: WakeFailureReason,
    ) {
        let (binary_missing, key_mismatch) = match reason {
            WakeFailureReason::None => (None, None),
            WakeFailureReason::BinaryMissing(detail) => (Some(detail), None),
            WakeFailureReason::KeyMismatch(detail) => (None, Some(detail)),
        };
        let anchor = {
            let mut entries = self
                .inner
                .entries
                .lock()
                .expect("WSL supervisor lock is not poisoned");
            if let Some(entry) = entries.get_mut(distro)
                && entry.generation == generation
            {
                entry.state = next_state;
                entry.in_flight = None;
                entry.binary_missing = binary_missing;
                entry.key_mismatch = key_mismatch;
                entry.anchor.take()
            } else {
                None
            }
        };
        if let Some(anchor) = anchor {
            anchor.kill().await;
        }
        self.notify_watcher();
    }

    fn spawn_anchor_exit_monitor(
        &self,
        distro: String,
        generation: u64,
        exited: oneshot::Receiver<WslAnchorExit>,
    ) {
        let supervisor = self.clone();
        tokio::spawn(async move {
            let exit = exited.await;
            let clear_vm_id = {
                let mut entries = supervisor
                    .inner
                    .entries
                    .lock()
                    .expect("WSL supervisor lock is not poisoned");
                let Some(entry) = entries.get_mut(&distro) else {
                    return;
                };
                if entry.generation != generation {
                    return;
                }
                entry.anchor = None;
                match exit {
                    Ok(WslAnchorExit::ManualStop) => {
                        entry.state = WslWakeState::ManuallyStopped;
                        false
                    }
                    Ok(WslAnchorExit::TerminatedBySupervisor) => false,
                    Ok(WslAnchorExit::Abrupt { .. }) | Err(_) => {
                        entry.state = WslWakeState::ExternallyStopped;
                        !entries.values().any(|other| other.state.is_active())
                    }
                }
            };
            if clear_vm_id {
                let _ = supervisor.inner.bridge.rebind_wsl_vm_id(None).await;
            }
            supervisor.notify_watcher();
        });
    }

    fn has_active_anchor(&self) -> bool {
        self.inner
            .entries
            .lock()
            .expect("WSL supervisor lock is not poisoned")
            .values()
            .any(|entry| entry.state.is_active())
    }

    fn watcher_should_poll(&self) -> bool {
        let (has_active_anchor, has_stopped_remote) = {
            let entries = self
                .inner
                .entries
                .lock()
                .expect("WSL supervisor lock is not poisoned");
            let active = entries.values().any(|entry| entry.state.is_active());
            let stopped = entries.values().any(|entry| entry.state.needs_watcher());
            (active, stopped)
        };
        let needs_vm_id_watch = self.inner.bridge.wsl_serving_enabled() && !has_active_anchor;
        needs_vm_id_watch || has_stopped_remote
    }

    async fn clear_vm_id_if_no_active_anchor(&self) {
        if !self.has_active_anchor() && self.inner.bridge.current_vm_id().is_some() {
            let _ = self.inner.bridge.rebind_wsl_vm_id(None).await;
        }
    }

    /// Executes one zero-wake `VmId` watcher cycle:
    /// 1. Polls `wsl.exe --list --running --quiet` (never wakes a stopped VM).
    /// 2. If empty, clears any stale `VmId` (when no anchor is active) and does
    ///    nothing else.
    /// 3. If at least one distro is running, queries `wslinfo --vm-id` on an
    ///    already-running distro and binds/re-binds Windows's `AF_HYPERV`
    ///    listener if `VmId` changed.
    /// 4. For any `ManuallyStopped` or `ExternallyStopped` configured distro
    ///    present in the running list, probes over `AF_HYPERV`; if it answers
    ///    `Available`, automatically re-attaches `__wsl-keep` and transitions
    ///    to `Running`.
    pub async fn run_watcher_tick(&self) {
        let running = match self.inner.host.list_running_distros().await {
            Ok(running) => running,
            Err(_) => return,
        };
        if running.is_empty() {
            // Empty output never wakes a stopped VM. Only clear a cached VmId
            // if the watcher itself previously observed running distros drop to
            // empty (abrupt anchor exits already clear VmId directly).
            if self.inner.watcher_saw_running.swap(false, Ordering::AcqRel) {
                self.clear_vm_id_if_no_active_anchor().await;
            }
            return;
        }
        self.inner
            .watcher_saw_running
            .store(true, Ordering::Release);

        // Prefer a configured WSL2 distro from the running list when querying
        // `wslinfo --vm-id` (in case a WSL1 distro is also running).
        let configured = self.inner.records.list();
        let mut query_order: Vec<&str> = Vec::with_capacity(running.len());
        for name in &running {
            if configured.iter().any(|record| record.distro == *name) {
                query_order.push(name.as_str());
            }
        }
        for name in &running {
            if !query_order.contains(&name.as_str()) {
                query_order.push(name.as_str());
            }
        }

        let mut detected_vm_id = None;
        for distro in query_order {
            if let Ok(vm_id) = self.inner.host.query_vm_id(distro).await {
                detected_vm_id = Some(vm_id);
                break;
            }
        }
        let Some(vm_id) = detected_vm_id else {
            return;
        };
        if self.inner.bridge.current_vm_id() != Some(vm_id) {
            let _ = self.inner.bridge.rebind_wsl_vm_id(Some(vm_id)).await;
        }

        // Check whether any `ManuallyStopped` or `ExternallyStopped` configured
        // distro is now answering over `AF_HYPERV` (user manually started
        // `shaman` inside WSL) and automatically re-attach `__wsl-keep`.
        let candidates: Vec<WslDistroRecord> = {
            let entries = self
                .inner
                .entries
                .lock()
                .expect("WSL supervisor lock is not poisoned");
            configured
                .into_iter()
                .filter(|record| {
                    running.iter().any(|name| name == &record.distro)
                        && entries
                            .get(&record.distro)
                            .is_some_and(|entry| entry.state.needs_watcher())
                })
                .collect()
        };

        for record in candidates {
            let probed = tokio::time::timeout(
                self.inner.timings.probe_timeout,
                self.inner.bridge.probe_remote_direct(&record.remote_name),
            )
            .await;
            if let Ok(Ok(probe)) = probed
                && matches!(
                    probe.health.status,
                    RemoteStatus::Available | RemoteStatus::Behind | RemoteStatus::Ahead
                )
            {
                self.reattach_manually_started_distro(&record).await;
            }
        }
    }

    async fn reattach_manually_started_distro(&self, record: &WslDistroRecord) {
        let (generation, previous_state, tx) = {
            let mut entries = self
                .inner
                .entries
                .lock()
                .expect("WSL supervisor lock is not poisoned");
            let Some(entry) = entries.get_mut(&record.distro) else {
                return;
            };
            if !entry.state.needs_watcher() {
                return;
            }
            let previous_state = entry.state;
            let (generation, previous_state, tx, _rx) = entry.begin_start(previous_state);
            (generation, previous_state, tx)
        };

        let outcome = match self
            .inner
            .host
            .spawn_anchor(
                &record.distro,
                &record.linux_executable,
                &self.inner.channel,
            )
            .await
        {
            Ok(SpawnedWslAnchor { handle, exited }) => {
                if self.install_anchor(&record.distro, generation, handle) {
                    self.mark_running(&record.distro, generation);
                    self.spawn_anchor_exit_monitor(record.distro.clone(), generation, exited);
                    Ok(())
                } else {
                    Err(WslWakeError::connection_failed(format!(
                        "WSL2 re-attach for `{}` was superseded",
                        record.distro
                    )))
                }
            }
            Err(_) => {
                // Restore `previous_state` so a failed re-attach never
                // downgrades `ManuallyStopped` to `ExternallyStopped` (which
                // would allow `Targeted` calls to override `Manual stop`).
                self.finish_wake_failure(
                    &record.distro,
                    generation,
                    previous_state,
                    WakeFailureReason::None,
                );
                let reason = match previous_state {
                    WslWakeState::ManuallyStopped => WslWakeError::unreachable(
                        UnreachableReason::WslServerStopped {
                            distro: record.distro.clone(),
                        },
                        format!(
                            "Shaman server inside WSL2 distro `{}` was manually stopped",
                            record.distro
                        ),
                    ),
                    _ => WslWakeError::unreachable(
                        UnreachableReason::WslDistroStopped {
                            distro: record.distro.clone(),
                        },
                        format!("WSL2 distro `{}` is stopped", record.distro),
                    ),
                };
                Err(reason)
            }
        };
        let _ = tx.send(Some(outcome));
    }
}

async fn wait_for_in_flight(
    rx: &mut watch::Receiver<Option<WakeOutcome>>,
) -> std::result::Result<(), WslWakeError> {
    match rx.wait_for(Option::is_some).await {
        Ok(guard) => match guard.as_ref().expect("wait_for ensured Some") {
            Ok(()) => Ok(()),
            Err(error) => Err(error.clone()),
        },
        Err(_) => Err(WslWakeError::connection_failed(
            "WSL2 wake attempt ended unexpectedly",
        )),
    }
}

/// Scripted in-memory fake [`WslHost`] for cross-platform unit and paired-server
/// integration tests (Spec #1034 Section 9).
#[cfg(test)]
pub mod testing {
    use std::sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    };

    use tokio::sync::{Notify, oneshot};

    use super::*;
    use crate::wsl::{
        host::WslCommandOutput,
        parse::{WslDistroInfo, WslDistroRunState},
    };

    /// Recorded `spawn_anchor` invocation for assertions.
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct AnchorSpawnCall {
        pub distro: String,
        pub linux_executable: String,
        pub channel: String,
    }

    type OnSpawnCallback = Arc<dyn Fn(&str, &str, &str) -> Result<(), WslHostError> + Send + Sync>;
    type OnCommandCallback =
        Arc<dyn Fn(&WslCommand) -> Result<WslCommandOutput, WslHostError> + Send + Sync>;

    struct ActiveFakeAnchor {
        distro: String,
        exit_tx: StdMutex<Option<oneshot::Sender<WslAnchorExit>>>,
        killed: Arc<std::sync::atomic::AtomicBool>,
    }

    impl ActiveFakeAnchor {
        fn send_exit(&self, exit: WslAnchorExit) {
            if let Some(tx) = self.exit_tx.lock().unwrap().take() {
                let _ = tx.send(exit);
            }
        }
    }

    struct FakeWslAnchorHandle {
        anchor: Arc<ActiveFakeAnchor>,
    }

    #[async_trait::async_trait]
    impl WslAnchor for FakeWslAnchorHandle {
        async fn kill(&self) {
            self.anchor.killed.store(true, Ordering::Release);
            self.anchor.send_exit(WslAnchorExit::TerminatedBySupervisor);
        }
    }

    struct FakeHostState {
        host_status: WslHostStatus,
        distros: Vec<WslDistroInfo>,
        running_distros: Vec<String>,
        vm_id: Option<VmId>,
        spawn_delay: Duration,
        spawn_gate: Option<Arc<Notify>>,
        anchors: Vec<Arc<ActiveFakeAnchor>>,
        spawn_calls: Vec<AnchorSpawnCall>,
        list_distros_calls: usize,
        list_running_calls: usize,
        query_vm_id_calls: usize,
        run_command_calls: usize,
        release_all_calls: usize,
        on_spawn: Option<OnSpawnCallback>,
        on_command: Option<OnCommandCallback>,
        missing_binaries: HashMap<(String, String), bool>,
    }

    /// Scripted in-memory [`WslHost`] fake supporting deterministic testing of
    /// every wake-gate transition, concurrent wake coalescing, `wsl --shutdown`,
    /// `Manual stop`, missing/recreated distros, and zero-wake `VmId` rotation.
    #[derive(Clone)]
    pub struct FakeWslHost {
        state: Arc<StdMutex<FakeHostState>>,
    }

    impl FakeWslHost {
        pub fn ready(vm_id: VmId, distros: Vec<WslDistroInfo>) -> Self {
            Self {
                state: Arc::new(StdMutex::new(FakeHostState {
                    host_status: WslHostStatus::Ready {
                        wsl_version: Some("2.3.26.0".to_owned()),
                    },
                    distros,
                    running_distros: Vec::new(),
                    vm_id: Some(vm_id),
                    spawn_delay: Duration::ZERO,
                    spawn_gate: None,
                    anchors: Vec::new(),
                    spawn_calls: Vec::new(),
                    list_distros_calls: 0,
                    list_running_calls: 0,
                    query_vm_id_calls: 0,
                    run_command_calls: 0,
                    release_all_calls: 0,
                    on_spawn: None,
                    on_command: None,
                    missing_binaries: HashMap::new(),
                })),
            }
        }

        pub fn set_host_status(&self, status: WslHostStatus) {
            self.state.lock().unwrap().host_status = status;
        }

        pub fn set_distros(&self, distros: Vec<WslDistroInfo>) {
            self.state.lock().unwrap().distros = distros;
        }

        pub fn set_running_distros(&self, running: Vec<String>) {
            self.state.lock().unwrap().running_distros = running;
        }

        pub fn set_vm_id(&self, vm_id: Option<VmId>) {
            self.state.lock().unwrap().vm_id = vm_id;
        }

        pub fn set_spawn_delay(&self, delay: Duration) {
            self.state.lock().unwrap().spawn_delay = delay;
        }

        pub fn set_spawn_gate(&self, gate: Option<Arc<Notify>>) {
            self.state.lock().unwrap().spawn_gate = gate;
        }

        pub fn set_binary_missing(&self, distro: &str, executable: &str, missing: bool) {
            self.state
                .lock()
                .unwrap()
                .missing_binaries
                .insert((distro.to_owned(), executable.to_owned()), missing);
        }

        pub fn set_on_spawn(&self, callback: OnSpawnCallback) {
            self.state.lock().unwrap().on_spawn = Some(callback);
        }

        pub fn set_on_command(&self, callback: OnCommandCallback) {
            self.state.lock().unwrap().on_command = Some(callback);
        }

        /// Simulates `wsl --shutdown`: abruptly terminates every live anchor,
        /// marks all distros stopped, and clears running distros + `vm_id`.
        pub fn simulate_wsl_shutdown(&self, next_vm_id: Option<VmId>) {
            let anchors = {
                let mut state = self.state.lock().unwrap();
                state.running_distros.clear();
                for distro in &mut state.distros {
                    distro.state = WslDistroRunState::Stopped;
                }
                state.vm_id = next_vm_id;
                std::mem::take(&mut state.anchors)
            };
            for anchor in anchors {
                anchor.send_exit(WslAnchorExit::Abrupt {
                    exit_code: Some(1),
                    detail: Some("wsl --shutdown".to_owned()),
                });
            }
        }

        /// Simulates `Manual stop` (`shaman server stop`) inside `distro`:
        /// exits that distro's anchor with `WslAnchorExit::ManualStop`.
        pub fn simulate_manual_stop(&self, distro: &str) {
            let matching: Vec<_> = {
                let mut state = self.state.lock().unwrap();
                let mut matched = Vec::new();
                state.anchors.retain(|anchor| {
                    if anchor.distro == distro {
                        matched.push(anchor.clone());
                        false
                    } else {
                        true
                    }
                });
                matched
            };
            for anchor in matching {
                anchor.send_exit(WslAnchorExit::ManualStop);
            }
        }

        /// Simulates an abrupt anchor exit for `distro` (e.g. `wsl --terminate`
        /// or missing binary inside a recreated distro).
        pub fn simulate_abrupt_exit(&self, distro: &str, exit_code: Option<i32>) {
            let matching: Vec<_> = {
                let mut state = self.state.lock().unwrap();
                state.running_distros.retain(|name| name != distro);
                let mut matched = Vec::new();
                state.anchors.retain(|anchor| {
                    if anchor.distro == distro {
                        matched.push(anchor.clone());
                        false
                    } else {
                        true
                    }
                });
                matched
            };
            for anchor in matching {
                anchor.send_exit(WslAnchorExit::Abrupt {
                    exit_code,
                    detail: None,
                });
            }
        }

        pub fn spawn_calls(&self) -> Vec<AnchorSpawnCall> {
            self.state.lock().unwrap().spawn_calls.clone()
        }

        pub fn spawn_count(&self) -> usize {
            self.state.lock().unwrap().spawn_calls.len()
        }

        pub fn list_distros_calls(&self) -> usize {
            self.state.lock().unwrap().list_distros_calls
        }

        pub fn list_running_calls(&self) -> usize {
            self.state.lock().unwrap().list_running_calls
        }

        pub fn query_vm_id_calls(&self) -> usize {
            self.state.lock().unwrap().query_vm_id_calls
        }

        pub fn run_command_calls(&self) -> usize {
            self.state.lock().unwrap().run_command_calls
        }

        pub fn clear_on_spawn(&self) {
            self.state.lock().unwrap().on_spawn = None;
        }

        pub fn release_all_calls(&self) -> usize {
            self.state.lock().unwrap().release_all_calls
        }

        pub fn active_anchor_count(&self) -> usize {
            self.state
                .lock()
                .unwrap()
                .anchors
                .iter()
                .filter(|anchor| {
                    !anchor.killed.load(Ordering::Acquire)
                        && anchor.exit_tx.lock().unwrap().is_some()
                })
                .count()
        }
    }

    #[async_trait::async_trait]
    impl WslHost for FakeWslHost {
        fn is_supported(&self) -> bool {
            true
        }

        async fn host_status(&self) -> WslHostStatus {
            self.state.lock().unwrap().host_status.clone()
        }

        async fn list_distros(&self) -> Result<Vec<WslDistroInfo>, WslHostError> {
            let mut state = self.state.lock().unwrap();
            state.list_distros_calls += 1;
            match &state.host_status {
                WslHostStatus::Ready { .. } => Ok(state.distros.clone()),
                WslHostStatus::NotInstalled { detail } | WslHostStatus::LegacyInbox { detail } => {
                    Err(WslHostError::Unavailable(detail.clone()))
                }
                WslHostStatus::Unsupported => Err(WslHostError::Unavailable(
                    "WSL2 is only supported on Windows".to_owned(),
                )),
            }
        }

        async fn list_running_distros(&self) -> Result<Vec<String>, WslHostError> {
            let mut state = self.state.lock().unwrap();
            state.list_running_calls += 1;
            Ok(state.running_distros.clone())
        }

        async fn query_vm_id(&self, _running_distro: &str) -> Result<VmId, WslHostError> {
            let mut state = self.state.lock().unwrap();
            state.query_vm_id_calls += 1;
            state
                .vm_id
                .ok_or_else(|| WslHostError::CommandFailed("no WSL2 VM running".to_owned()))
        }

        async fn run_command(&self, command: WslCommand) -> Result<WslCommandOutput, WslHostError> {
            let (callback, missing) = {
                let mut state = self.state.lock().unwrap();
                state.run_command_calls += 1;
                let missing = if command.program == "test"
                    && command.args.len() == 2
                    && command.args[0] == "-x"
                {
                    state
                        .missing_binaries
                        .get(&(command.distro.clone(), command.args[1].clone()))
                        .copied()
                } else {
                    None
                };
                (state.on_command.clone(), missing)
            };
            if let Some(callback) = callback {
                return callback(&command);
            }
            if let Some(is_missing) = missing {
                return Ok(WslCommandOutput {
                    exit_code: Some(if is_missing { 1 } else { 0 }),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                });
            }
            Ok(WslCommandOutput {
                exit_code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
        }

        async fn spawn_anchor(
            &self,
            distro: &str,
            linux_executable: &str,
            channel: &str,
        ) -> Result<SpawnedWslAnchor, WslHostError> {
            let (delay, gate, on_spawn, missing) = {
                let mut state = self.state.lock().unwrap();
                state.spawn_calls.push(AnchorSpawnCall {
                    distro: distro.to_owned(),
                    linux_executable: linux_executable.to_owned(),
                    channel: channel.to_owned(),
                });
                let missing = state
                    .missing_binaries
                    .get(&(distro.to_owned(), linux_executable.to_owned()))
                    .copied()
                    .unwrap_or(false);
                (
                    state.spawn_delay,
                    state.spawn_gate.clone(),
                    state.on_spawn.clone(),
                    missing,
                )
            };
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if let Some(gate) = gate {
                gate.notified().await;
            }
            if let Some(callback) = on_spawn {
                callback(distro, linux_executable, channel)?;
            }
            let (exit_tx, exit_rx) = oneshot::channel();
            let active = Arc::new(ActiveFakeAnchor {
                distro: distro.to_owned(),
                exit_tx: StdMutex::new(Some(exit_tx)),
                killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            });
            {
                let mut state = self.state.lock().unwrap();
                if !state.running_distros.iter().any(|name| name == distro) {
                    state.running_distros.push(distro.to_owned());
                }
                for info in &mut state.distros {
                    if info.name == distro {
                        info.state = WslDistroRunState::Running;
                    }
                }
                state.anchors.push(active.clone());
            }
            if missing {
                active.send_exit(WslAnchorExit::Abrupt {
                    exit_code: Some(127),
                    detail: Some("execvpe failed: No such file or directory".to_owned()),
                });
            }
            Ok(SpawnedWslAnchor {
                handle: Box::new(FakeWslAnchorHandle { anchor: active }),
                exited: exit_rx,
            })
        }

        fn release_all_anchors(&self) {
            let anchors = {
                let mut state = self.state.lock().unwrap();
                state.release_all_calls += 1;
                std::mem::take(&mut state.anchors)
            };
            for anchor in anchors {
                anchor.killed.store(true, Ordering::Release);
                anchor.send_exit(WslAnchorExit::TerminatedBySupervisor);
            }
        }
    }

    /// Lightweight in-memory [`WslServingBridge`] for unit tests of
    /// [`WslSupervisor`].
    #[derive(Clone)]
    pub struct FakeServingBridge {
        state: Arc<StdMutex<FakeBridgeState>>,
        probe_calls: Arc<AtomicUsize>,
    }

    struct FakeBridgeState {
        wsl_serving_enabled: bool,
        vm_id: Option<VmId>,
        rebind_history: Vec<Option<VmId>>,
        remote_status: HashMap<String, RemoteStatus>,
        remote_wrong_pin: HashMap<String, bool>,
    }

    impl FakeServingBridge {
        pub fn new() -> Self {
            Self {
                state: Arc::new(StdMutex::new(FakeBridgeState {
                    wsl_serving_enabled: false,
                    vm_id: None,
                    rebind_history: Vec::new(),
                    remote_status: HashMap::new(),
                    remote_wrong_pin: HashMap::new(),
                })),
                probe_calls: Arc::new(AtomicUsize::new(0)),
            }
        }

        pub fn set_wsl_serving_enabled(&self, enabled: bool) {
            self.state.lock().unwrap().wsl_serving_enabled = enabled;
        }

        pub fn set_remote_status(&self, remote_name: &str, status: RemoteStatus) {
            self.state
                .lock()
                .unwrap()
                .remote_status
                .insert(remote_name.to_owned(), status);
        }

        pub fn set_remote_wrong_pin(&self, remote_name: &str, wrong_pin: bool) {
            self.state
                .lock()
                .unwrap()
                .remote_wrong_pin
                .insert(remote_name.to_owned(), wrong_pin);
        }

        pub fn rebind_history(&self) -> Vec<Option<VmId>> {
            self.state.lock().unwrap().rebind_history.clone()
        }

        pub fn probe_calls(&self) -> usize {
            self.probe_calls.load(Ordering::Acquire)
        }
    }

    impl Default for FakeServingBridge {
        fn default() -> Self {
            Self::new()
        }
    }

    #[async_trait::async_trait]
    impl WslServingBridge for FakeServingBridge {
        fn wsl_serving_enabled(&self) -> bool {
            self.state.lock().unwrap().wsl_serving_enabled
        }

        fn current_vm_id(&self) -> Option<VmId> {
            self.state.lock().unwrap().vm_id
        }

        async fn rebind_wsl_vm_id(&self, vm_id: Option<VmId>) -> Result<()> {
            let mut state = self.state.lock().unwrap();
            state.vm_id = vm_id;
            state.rebind_history.push(vm_id);
            Ok(())
        }

        async fn probe_remote_direct(
            &self,
            remote_name: &str,
        ) -> std::result::Result<RemoteProbe, PairingFailure> {
            self.probe_calls.fetch_add(1, Ordering::AcqRel);
            let (status, wrong_pin) = {
                let state = self.state.lock().unwrap();
                (
                    state
                        .remote_status
                        .get(remote_name)
                        .copied()
                        .unwrap_or(RemoteStatus::Unavailable),
                    state
                        .remote_wrong_pin
                        .get(remote_name)
                        .copied()
                        .unwrap_or(false),
                )
            };
            Ok(RemoteProbe {
                health: crate::protocol::RemoteHealth {
                    protocol_version: (status == RemoteStatus::Available)
                        .then_some(crate::protocol::PROTOCOL_VERSION),
                    status,
                    unreachable: None,
                    host: None,
                    wrong_pin,
                },
                wrong_pin_on_wsl: wrong_pin,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::Notify;
    use uuid::Uuid;

    use super::{
        testing::{FakeServingBridge, FakeWslHost},
        *,
    };
    use crate::wsl::parse::{WslDistroInfo, WslDistroRunState};

    fn ubuntu_info(state: WslDistroRunState) -> WslDistroInfo {
        WslDistroInfo {
            name: "Ubuntu-24.04".to_owned(),
            state,
            version: 2,
            is_default: true,
        }
    }

    fn ubuntu_record() -> WslDistroRecord {
        WslDistroRecord {
            distro: "Ubuntu-24.04".to_owned(),
            remote_name: "Ubuntu-24.04".to_owned(),
            vsock_port: 0x5348_0001,
            linux_executable: "/home/user/.local/bin/shaman".to_owned(),
        }
    }

    fn fast_timings() -> WslSupervisorTimings {
        WslSupervisorTimings {
            watcher_poll_interval: Duration::from_millis(15),
            wake_timeout: Duration::from_millis(500),
            wake_poll_interval: Duration::from_millis(5),
            probe_timeout: Duration::from_millis(100),
        }
    }

    fn expect_ok(result: std::result::Result<(), WslWakeError>, context: &str) {
        if let Err(err) = result {
            panic!("{context}: {:?}: {}", err.code, err.message);
        }
    }

    async fn wait_for_state(supervisor: &WslSupervisor, distro: &str, expected: WslWakeState) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while supervisor.wake_state(distro) != Some(expected) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for `{distro}` state {expected:?}, got {:?}",
                supervisor.wake_state(distro)
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn lazy_wake_never_boots_on_startup_and_coalesces_concurrent_wakes() {
        let dir = tempfile::tempdir().unwrap();
        let vm1 = VmId(Uuid::new_v4());
        let host = FakeWslHost::ready(vm1, vec![ubuntu_info(WslDistroRunState::Stopped)]);
        let gate = Arc::new(Notify::new());
        host.set_spawn_gate(Some(gate.clone()));

        let bridge = FakeServingBridge::new();
        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Available);

        let supervisor = WslSupervisor::new(
            "release",
            dir.path(),
            Arc::new(host.clone()),
            Arc::new(bridge.clone()),
            fast_timings(),
        )
        .unwrap();
        supervisor
            .register_distro(ubuntu_record(), WslWakeState::Dormant)
            .unwrap();

        // Startup must never eagerly boot WSL2 or run wsl.exe.
        assert_eq!(
            supervisor.wake_state("Ubuntu-24.04"),
            Some(WslWakeState::Dormant)
        );
        assert_eq!(host.spawn_count(), 0);
        assert_eq!(host.list_distros_calls(), 0);
        assert_eq!(host.query_vm_id_calls(), 0);

        // Fire 5 concurrent wake demands — all must coalesce onto ONE spawn.
        let mut tasks = Vec::new();
        for _ in 0..5 {
            let sup = supervisor.clone();
            tasks.push(tokio::spawn(async move {
                sup.ensure_remote_ready("Ubuntu-24.04", WakeDemand::Passive)
                    .await
            }));
        }

        wait_for_state(&supervisor, "Ubuntu-24.04", WslWakeState::Starting).await;
        // Give all 5 callers a brief moment to enter the coalesced wait.
        tokio::time::sleep(Duration::from_millis(20)).await;
        gate.notify_waiters();

        for task in tasks {
            expect_ok(task.await.unwrap(), "coalesced wake succeeds");
        }
        assert_eq!(
            supervisor.wake_state("Ubuntu-24.04"),
            Some(WslWakeState::Running)
        );
        assert_eq!(
            host.spawn_count(),
            1,
            "concurrent wakes must coalesce onto one spawn"
        );
        assert_eq!(bridge.current_vm_id(), Some(vm1));
        assert_eq!(
            host.spawn_calls()[0],
            testing::AnchorSpawnCall {
                distro: "Ubuntu-24.04".to_owned(),
                linux_executable: "/home/user/.local/bin/shaman".to_owned(),
                channel: "release".to_owned(),
            }
        );
    }

    #[tokio::test]
    async fn externally_stopped_suppresses_passive_retries_and_wakes_on_targeted_or_explicit() {
        let dir = tempfile::tempdir().unwrap();
        let vm1 = VmId(Uuid::new_v4());
        let vm2 = VmId(Uuid::new_v4());
        let host = FakeWslHost::ready(vm1, vec![ubuntu_info(WslDistroRunState::Stopped)]);
        let bridge = FakeServingBridge::new();
        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Available);

        let supervisor = WslSupervisor::new(
            "release",
            dir.path(),
            Arc::new(host.clone()),
            Arc::new(bridge.clone()),
            fast_timings(),
        )
        .unwrap();
        supervisor
            .register_distro(ubuntu_record(), WslWakeState::Dormant)
            .unwrap();

        // First demand wakes from Dormant.
        expect_ok(
            supervisor
                .ensure_remote_ready("Ubuntu-24.04", WakeDemand::Passive)
                .await,
            "first demand wakes from Dormant",
        );
        assert_eq!(
            supervisor.wake_state("Ubuntu-24.04"),
            Some(WslWakeState::Running)
        );
        assert_eq!(bridge.current_vm_id(), Some(vm1));

        // Simulate `wsl --shutdown` (abrupt anchor exit).
        host.simulate_wsl_shutdown(Some(vm2));
        wait_for_state(&supervisor, "Ubuntu-24.04", WslWakeState::ExternallyStopped).await;
        assert_eq!(
            bridge.current_vm_id(),
            None,
            "cached VmId must clear on wsl --shutdown"
        );

        // 5s background SSE retry (`Passive`) must NOT reboot the VM and must map to WslDistroStopped.
        let err = supervisor
            .ensure_remote_ready("Ubuntu-24.04", WakeDemand::Passive)
            .await
            .unwrap_err();
        assert_eq!(
            err.unreachable,
            Some(UnreachableReason::WslDistroStopped {
                distro: "Ubuntu-24.04".to_owned()
            })
        );
        assert_eq!(
            host.spawn_count(),
            1,
            "passive retry must not spawn wsl.exe"
        );

        // Targeted demand (a Landing move / Prompt / Broker tool naming origin)
        // wakes it with vm2.
        expect_ok(
            supervisor
                .ensure_remote_ready("Ubuntu-24.04", WakeDemand::Targeted)
                .await,
            "targeted demand wakes ExternallyStopped",
        );
        assert_eq!(
            supervisor.wake_state("Ubuntu-24.04"),
            Some(WslWakeState::Running)
        );
        assert_eq!(host.spawn_count(), 2);
        assert_eq!(bridge.current_vm_id(), Some(vm2));
    }

    #[tokio::test]
    async fn manually_stopped_suppresses_passive_and_targeted_and_wakes_only_on_explicit_user() {
        let dir = tempfile::tempdir().unwrap();
        let vm1 = VmId(Uuid::new_v4());
        let host = FakeWslHost::ready(vm1, vec![ubuntu_info(WslDistroRunState::Stopped)]);
        let bridge = FakeServingBridge::new();
        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Available);

        let supervisor = WslSupervisor::new(
            "release",
            dir.path(),
            Arc::new(host.clone()),
            Arc::new(bridge.clone()),
            fast_timings(),
        )
        .unwrap();
        supervisor
            .register_distro(ubuntu_record(), WslWakeState::Dormant)
            .unwrap();
        expect_ok(
            supervisor
                .ensure_remote_ready("Ubuntu-24.04", WakeDemand::Passive)
                .await,
            "wake from Dormant",
        );

        // Simulate `Manual stop` inside WSL2 (`__wsl-keep` exits with manual-stop code).
        host.simulate_manual_stop("Ubuntu-24.04");
        wait_for_state(&supervisor, "Ubuntu-24.04", WslWakeState::ManuallyStopped).await;

        // Both Passive AND Targeted demands must be suppressed and map to WslServerStopped.
        for demand in [WakeDemand::Passive, WakeDemand::Targeted] {
            let err = supervisor
                .ensure_remote_ready("Ubuntu-24.04", demand)
                .await
                .unwrap_err();
            assert_eq!(
                err.unreachable,
                Some(UnreachableReason::WslServerStopped {
                    distro: "Ubuntu-24.04".to_owned()
                })
            );
        }
        assert_eq!(
            host.spawn_count(),
            1,
            "neither passive nor targeted may override Manual stop"
        );

        // Explicit user wake ("Try again" / `shaman wsl start`) overrides ManuallyStopped.
        expect_ok(
            supervisor
                .ensure_remote_ready("Ubuntu-24.04", WakeDemand::ExplicitUser)
                .await,
            "explicit user wake overrides ManuallyStopped",
        );
        assert_eq!(
            supervisor.wake_state("Ubuntu-24.04"),
            Some(WslWakeState::Running)
        );
        assert_eq!(host.spawn_count(), 2);
    }

    #[tokio::test]
    async fn missing_distro_never_spawns_wsl_and_explicit_retry_rechecks_list_first() {
        let dir = tempfile::tempdir().unwrap();
        let vm1 = VmId(Uuid::new_v4());
        // Distro unregistered before Windows wakes it.
        let host = FakeWslHost::ready(vm1, vec![]);
        let bridge = FakeServingBridge::new();
        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Available);

        let supervisor = WslSupervisor::new(
            "release",
            dir.path(),
            Arc::new(host.clone()),
            Arc::new(bridge.clone()),
            fast_timings(),
        )
        .unwrap();
        supervisor
            .register_distro(ubuntu_record(), WslWakeState::Dormant)
            .unwrap();

        // First wake sees distro absent -> transitions to Missing without spawning anchor.
        let err = supervisor
            .ensure_remote_ready("Ubuntu-24.04", WakeDemand::Passive)
            .await
            .unwrap_err();
        assert_eq!(
            err.unreachable,
            Some(UnreachableReason::WslDistroMissing {
                distro: "Ubuntu-24.04".to_owned()
            })
        );
        assert_eq!(
            supervisor.wake_state("Ubuntu-24.04"),
            Some(WslWakeState::Missing)
        );
        assert_eq!(host.spawn_count(), 0);

        // Passive and Targeted retries stay Missing without touching `list_distros` or spawning.
        let list_before = host.list_distros_calls();
        for demand in [WakeDemand::Passive, WakeDemand::Targeted] {
            let err = supervisor
                .ensure_remote_ready("Ubuntu-24.04", demand)
                .await
                .unwrap_err();
            assert_eq!(
                err.unreachable,
                Some(UnreachableReason::WslDistroMissing {
                    distro: "Ubuntu-24.04".to_owned()
                })
            );
        }
        assert_eq!(host.list_distros_calls(), list_before);
        assert_eq!(host.spawn_count(), 0);

        // Explicit retry re-checks `list_distros()`, still absent -> never spawns.
        let err = supervisor
            .ensure_remote_ready("Ubuntu-24.04", WakeDemand::ExplicitUser)
            .await
            .unwrap_err();
        assert_eq!(
            err.unreachable,
            Some(UnreachableReason::WslDistroMissing {
                distro: "Ubuntu-24.04".to_owned()
            })
        );
        assert_eq!(host.list_distros_calls(), list_before + 1);
        assert_eq!(host.spawn_count(), 0);

        // Distro reappears -> Explicit retry re-checks and wakes it!
        host.set_distros(vec![ubuntu_info(WslDistroRunState::Stopped)]);
        expect_ok(
            supervisor
                .ensure_remote_ready("Ubuntu-24.04", WakeDemand::ExplicitUser)
                .await,
            "explicit retry wakes reappeared distro",
        );
        assert_eq!(
            supervisor.wake_state("Ubuntu-24.04"),
            Some(WslWakeState::Running)
        );
        assert_eq!(host.spawn_count(), 1);
    }

    #[tokio::test]
    async fn host_unavailable_and_wsl1_map_to_wsl_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let vm1 = VmId(Uuid::new_v4());
        let host = FakeWslHost::ready(vm1, vec![ubuntu_info(WslDistroRunState::Stopped)]);
        host.set_host_status(WslHostStatus::LegacyInbox {
            detail: "run `wsl --update`".to_owned(),
        });
        let bridge = FakeServingBridge::new();

        let supervisor = WslSupervisor::new(
            "release",
            dir.path(),
            Arc::new(host.clone()),
            Arc::new(bridge.clone()),
            fast_timings(),
        )
        .unwrap();
        supervisor
            .register_distro(ubuntu_record(), WslWakeState::Dormant)
            .unwrap();

        let err = supervisor
            .ensure_remote_ready("Ubuntu-24.04", WakeDemand::Passive)
            .await
            .unwrap_err();
        assert_eq!(
            err.unreachable,
            Some(UnreachableReason::WslUnavailable {
                detail: "run `wsl --update`".to_owned()
            })
        );
        assert_eq!(host.spawn_count(), 0);

        // WSL1 distro also maps cleanly to WslUnavailable without spawning anchor.
        host.set_host_status(WslHostStatus::Ready {
            wsl_version: Some("2.3.26.0".to_owned()),
        });
        host.set_distros(vec![WslDistroInfo {
            name: "Ubuntu-24.04".to_owned(),
            state: WslDistroRunState::Stopped,
            version: 1,
            is_default: true,
        }]);
        let err = supervisor
            .ensure_remote_ready("Ubuntu-24.04", WakeDemand::ExplicitUser)
            .await
            .unwrap_err();
        assert!(matches!(
            err.unreachable,
            Some(UnreachableReason::WslUnavailable { .. })
        ));
        assert_eq!(host.spawn_count(), 0);
    }

    #[tokio::test]
    async fn zero_wake_watcher_never_wakes_stopped_vm_rebinds_vm_id_and_reanchors_manual_restart() {
        let dir = tempfile::tempdir().unwrap();
        let vm1 = VmId(Uuid::new_v4());
        let vm2 = VmId(Uuid::new_v4());
        let host = FakeWslHost::ready(vm1, vec![ubuntu_info(WslDistroRunState::Stopped)]);
        let bridge = FakeServingBridge::new();
        bridge.set_wsl_serving_enabled(true);
        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Unavailable);

        let supervisor = WslSupervisor::new(
            "release",
            dir.path(),
            Arc::new(host.clone()),
            Arc::new(bridge.clone()),
            fast_timings(),
        )
        .unwrap();
        supervisor
            .register_distro(ubuntu_record(), WslWakeState::ManuallyStopped)
            .unwrap();

        // 1. Empty `--list --running --quiet`: must NOT query vm_id or spawn anything.
        supervisor.run_watcher_tick().await;
        assert_eq!(host.list_running_calls(), 1);
        assert_eq!(host.query_vm_id_calls(), 0);
        assert_eq!(host.spawn_count(), 0);
        assert_eq!(bridge.current_vm_id(), None);

        // 2. User opens a WSL shell (Ubuntu is running, VM has vm2), but has NOT started shaman yet.
        host.set_vm_id(Some(vm2));
        host.set_running_distros(vec!["Ubuntu-24.04".to_owned()]);
        supervisor.run_watcher_tick().await;
        assert_eq!(
            bridge.current_vm_id(),
            Some(vm2),
            "watcher must bind Windows AF_HYPERV listener to vm2 once a WSL2 distro is running"
        );
        assert_eq!(
            host.spawn_count(),
            0,
            "watcher must NOT re-attach __wsl-keep while shaman is still stopped inside WSL"
        );
        assert_eq!(
            supervisor.wake_state("Ubuntu-24.04"),
            Some(WslWakeState::ManuallyStopped)
        );

        // 3. User manually starts `shaman` inside Ubuntu -> Remote answers Available over AF_HYPERV.
        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Available);
        supervisor.run_watcher_tick().await;
        assert_eq!(
            supervisor.wake_state("Ubuntu-24.04"),
            Some(WslWakeState::Running),
            "watcher must automatically re-anchor manually restarted WSL2 server"
        );
        assert_eq!(host.spawn_count(), 1);
    }

    #[tokio::test]
    async fn recreated_distro_missing_binary_and_key_mismatch_never_auto_reinstall_or_trust() {
        let dir = tempfile::tempdir().unwrap();
        let vm1 = VmId(Uuid::new_v4());
        let host = FakeWslHost::ready(vm1, vec![ubuntu_info(WslDistroRunState::Stopped)]);
        host.set_binary_missing("Ubuntu-24.04", "/home/user/.local/bin/shaman", true);
        let bridge = FakeServingBridge::new();
        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Unavailable);

        let supervisor = WslSupervisor::new(
            "release",
            dir.path(),
            Arc::new(host.clone()),
            Arc::new(bridge.clone()),
            fast_timings(),
        )
        .unwrap();
        supervisor
            .register_distro(ubuntu_record(), WslWakeState::Dormant)
            .unwrap();

        let err = supervisor
            .ensure_remote_ready("Ubuntu-24.04", WakeDemand::ExplicitUser)
            .await
            .unwrap_err();
        assert_eq!(err.code, SessionErrorCode::PairingConnectionFailed);
        assert!(err.message.contains("/home/user/.local/bin/shaman"));
        assert!(supervisor.binary_missing("Ubuntu-24.04").is_some());
        // Distro record stays intact (never auto-deleted).
        assert!(supervisor.records().by_distro("Ubuntu-24.04").is_some());

        // Now simulate a recreated distro where shaman IS installed but with a
        // rotated identity key: the probe returns Unavailable + wrong_pin_on_wsl
        // (not Revoked), and the wake supervisor fails fast with KeyMismatch
        // guidance while keeping the error code non-revoked (`PairingConnectionFailed`).
        host.set_binary_missing("Ubuntu-24.04", "/home/user/.local/bin/shaman", false);
        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Unavailable);
        bridge.set_remote_wrong_pin("Ubuntu-24.04", true);
        let err = supervisor
            .ensure_remote_ready("Ubuntu-24.04", WakeDemand::ExplicitUser)
            .await
            .unwrap_err();
        assert!(err.key_mismatch);
        assert_eq!(err.code, SessionErrorCode::PairingConnectionFailed);
        assert!(err.message.contains("different identity key"));
        assert!(supervisor.key_mismatch("Ubuntu-24.04").is_some());
        assert!(supervisor.records().by_distro("Ubuntu-24.04").is_some());
        assert_eq!(host.active_anchor_count(), 0);

        // Genuine authenticated revocation (pinned server answers Revoked) still
        // surfaces PairingAuthenticationFailed without key_mismatch.
        bridge.set_remote_wrong_pin("Ubuntu-24.04", false);
        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Revoked);
        let err = supervisor
            .ensure_remote_ready("Ubuntu-24.04", WakeDemand::ExplicitUser)
            .await
            .unwrap_err();
        assert!(!err.key_mismatch);
        assert_eq!(err.code, SessionErrorCode::PairingAuthenticationFailed);
        assert!(supervisor.key_mismatch("Ubuntu-24.04").is_none());
        assert_eq!(host.active_anchor_count(), 0);
    }

    #[tokio::test]
    async fn shutdown_drops_only_anchors_and_preserves_records() {
        let dir = tempfile::tempdir().unwrap();
        let vm1 = VmId(Uuid::new_v4());
        let host = FakeWslHost::ready(vm1, vec![ubuntu_info(WslDistroRunState::Stopped)]);
        let bridge = FakeServingBridge::new();
        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Available);

        let supervisor = WslSupervisor::new(
            "release",
            dir.path(),
            Arc::new(host.clone()),
            Arc::new(bridge.clone()),
            fast_timings(),
        )
        .unwrap();
        supervisor
            .register_distro(ubuntu_record(), WslWakeState::Dormant)
            .unwrap();
        expect_ok(
            supervisor
                .ensure_remote_ready("Ubuntu-24.04", WakeDemand::Passive)
                .await,
            "wake before shutdown",
        );
        assert_eq!(host.active_anchor_count(), 1);

        supervisor.shutdown().await;
        assert_eq!(host.active_anchor_count(), 0);
        assert_eq!(host.release_all_calls(), 1);
        // Distro record remains intact on disk for the next Windows Server start.
        assert!(
            WslDistroStore::load(dir.path())
                .unwrap()
                .by_distro("Ubuntu-24.04")
                .is_some()
        );
    }

    #[tokio::test]
    async fn early_abrupt_exit_during_starting_never_reboots_or_misclassifies_binary_missing() {
        let dir = tempfile::tempdir().unwrap();
        let vm1 = VmId(Uuid::new_v4());
        let host = FakeWslHost::ready(vm1, vec![ubuntu_info(WslDistroRunState::Stopped)]);
        let bridge = FakeServingBridge::new();
        // Keep remote Unavailable so wake stays in `Starting` awaiting readiness.
        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Unavailable);

        let supervisor = WslSupervisor::new(
            "release",
            dir.path(),
            Arc::new(host.clone()),
            Arc::new(bridge.clone()),
            fast_timings(),
        )
        .unwrap();
        supervisor
            .register_distro(ubuntu_record(), WslWakeState::Dormant)
            .unwrap();

        let sup = supervisor.clone();
        let wake = tokio::spawn(async move {
            sup.ensure_remote_ready("Ubuntu-24.04", WakeDemand::ExplicitUser)
                .await
        });

        // Wait until the anchor has spawned and VmId has been bound while still in `Starting`.
        let deadline = Instant::now() + Duration::from_secs(2);
        while bridge.current_vm_id() != Some(vm1) {
            assert!(Instant::now() < deadline, "timed out waiting for VmId bind");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            supervisor.wake_state("Ubuntu-24.04"),
            Some(WslWakeState::Starting)
        );

        // Simulate `wsl --shutdown` mid-Starting: stops distro and exits anchor abruptly.
        host.simulate_wsl_shutdown(None);

        let err = wake.await.unwrap().unwrap_err();
        assert_eq!(
            err.unreachable,
            Some(UnreachableReason::WslDistroStopped {
                distro: "Ubuntu-24.04".to_owned()
            }),
            "abrupt stop during Starting must map to WslDistroStopped"
        );
        assert_eq!(
            host.run_command_calls(),
            0,
            "handle_early_anchor_exit must never invoke wsl.exe -d <distro> on a stopped distro"
        );
        assert!(
            supervisor.binary_missing("Ubuntu-24.04").is_none(),
            "abrupt stop during Starting must not be misclassified as BinaryMissing"
        );
        assert_eq!(
            bridge.current_vm_id(),
            None,
            "cached VmId must be cleared on abrupt exit during Starting"
        );
        assert_eq!(
            supervisor.wake_state("Ubuntu-24.04"),
            Some(WslWakeState::ExternallyStopped)
        );
    }

    #[tokio::test]
    async fn watcher_reattach_handles_behind_ahead_coalesces_callers_and_preserves_manually_stopped_on_failure()
     {
        let dir = tempfile::tempdir().unwrap();
        let vm1 = VmId(Uuid::new_v4());
        let host = FakeWslHost::ready(vm1, vec![ubuntu_info(WslDistroRunState::Running)]);
        host.set_running_distros(vec!["Ubuntu-24.04".to_owned()]);
        let bridge = FakeServingBridge::new();
        // Remote answers `Behind` (protocol version older, still reachable).
        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Behind);

        let supervisor = WslSupervisor::new(
            "release",
            dir.path(),
            Arc::new(host.clone()),
            Arc::new(bridge.clone()),
            fast_timings(),
        )
        .unwrap();
        supervisor
            .register_distro(ubuntu_record(), WslWakeState::ManuallyStopped)
            .unwrap();

        // Gate the watcher's spawn_anchor so we can race a concurrent caller against it.
        let gate = Arc::new(Notify::new());
        host.set_spawn_gate(Some(gate.clone()));

        let watcher_sup = supervisor.clone();
        let watcher_tick = tokio::spawn(async move { watcher_sup.run_watcher_tick().await });
        wait_for_state(&supervisor, "Ubuntu-24.04", WslWakeState::Starting).await;

        let caller_sup = supervisor.clone();
        let concurrent_caller = tokio::spawn(async move {
            caller_sup
                .ensure_remote_ready("Ubuntu-24.04", WakeDemand::ExplicitUser)
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        gate.notify_waiters();

        watcher_tick.await.unwrap();
        expect_ok(
            concurrent_caller.await.unwrap(),
            "caller coalesced onto watcher re-attach succeeds",
        );
        assert_eq!(
            supervisor.wake_state("Ubuntu-24.04"),
            Some(WslWakeState::Running)
        );
        assert_eq!(
            host.spawn_count(),
            1,
            "concurrent caller must coalesce onto watcher re-attach with a single anchor spawn"
        );

        // Also verify `Ahead` triggers re-attach and that a spawn failure preserves `ManuallyStopped`.
        host.set_spawn_gate(None);
        host.simulate_manual_stop("Ubuntu-24.04");
        wait_for_state(&supervisor, "Ubuntu-24.04", WslWakeState::ManuallyStopped).await;

        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Ahead);
        host.set_on_spawn(Arc::new(|_, _, _| {
            Err(WslHostError::CommandFailed(
                "transient spawn error".to_owned(),
            ))
        }));
        supervisor.run_watcher_tick().await;
        assert_eq!(
            supervisor.wake_state("Ubuntu-24.04"),
            Some(WslWakeState::ManuallyStopped),
            "failed watcher re-attach must preserve ManuallyStopped and never downgrade to ExternallyStopped"
        );
        let err = supervisor
            .ensure_remote_ready("Ubuntu-24.04", WakeDemand::Targeted)
            .await
            .unwrap_err();
        assert_eq!(
            err.unreachable,
            Some(UnreachableReason::WslServerStopped {
                distro: "Ubuntu-24.04".to_owned()
            })
        );

        // Once spawn succeeds again, `Ahead` re-attaches cleanly to Running.
        host.clear_on_spawn();
        supervisor.run_watcher_tick().await;
        assert_eq!(
            supervisor.wake_state("Ubuntu-24.04"),
            Some(WslWakeState::Running)
        );
    }
}
