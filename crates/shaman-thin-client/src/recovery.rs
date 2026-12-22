//! Device-wide visibility, scene/path classification, and coalesced per-remote
//! connection recovery for the iOS thin Client (ADR-0123, Spec #1168 Phase 2,
//! #1188).
//!
//! Responsibilities:
//! - Track per-scene foreground/inactive/background/disconnected transitions
//!   across windows, distinguishing transient system overlays from genuine last
//!   background departure and genuine foreground return.
//! - Track each window's actual visible session origin (including settled
//!   readers and remote subagents whose origin differs from the window's
//!   outlook; listings alone are idle).
//! - Classify typed [`NetworkPathUpdate`] snapshots with monotonic generation
//!   fencing, detecting connectivity loss/restoration, route/interface/family
//!   changes, VPN gain/loss while satisfied, Low Data Mode (`is_constrained`),
//!   and local network policy failures.
//! - Run at most ONE coalesced recovery effort per paired Remote across all
//!   windows: validating survivors and preparing alternatives in parallel with
//!   an injectable 500 ms promotion threshold, applying active (250 ms – 5 s)
//!   vs foreground idle (2 s – 30 s) jittered exponential backoff, suspending
//!   dials on lost connectivity or backgrounding, suspending futile retries
//!   when blocked on a user remedy, bypassing backoff on connectivity
//!   restoration or explicit retry, and coalescing concurrent events without
//!   extending interruption deadlines.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use shaman_pairing::{ConnectionCheckOrReplaceOutcome, JitteredBackoff, PairingFailure, Redeemer};
use shaman_protocol::SessionErrorCode;
use tokio::{
    runtime::Handle,
    sync::{Notify, watch},
    task::JoinHandle,
};

use crate::{
    behind::Behind,
    lan_discovery::{NetworkPathUpdate, NetworkUnsatisfiedReason},
    reach::{ConnectionStanding, Network, Reach, Unreached},
};

/// Default promotion threshold when a suspect surviving path makes no progress
/// while a healthy replacement is ready (ADR-0123).
pub const DEFAULT_PROMOTE_AFTER: Duration = Duration::from_millis(500);

/// Default delay after interruption begins before showing a subdued
/// `"Reconnecting"` indication (ADR-0123, ADR-0124).
pub const DEFAULT_RECONNECTING_AFTER: Duration = Duration::from_secs(1);

/// Default active-viewing retry backoff bounds (250 ms – 5 s, equal jitter;
/// ADR-0123).
pub const DEFAULT_ACTIVE_RETRY_INITIAL: Duration = Duration::from_millis(250);
pub const DEFAULT_ACTIVE_RETRY_MAX: Duration = Duration::from_secs(5);

/// Default foreground-idle retry backoff bounds (2 s – 30 s, equal jitter;
/// ADR-0123).
pub const DEFAULT_FOREGROUND_RETRY_INITIAL: Duration = Duration::from_secs(2);
pub const DEFAULT_FOREGROUND_RETRY_MAX: Duration = Duration::from_secs(30);

/// Lifecycle state of one iOS window scene (`UIWindowScene`) reported by Swift.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum AppSceneState {
    ForegroundActive,
    ForegroundInactive,
    Background,
    Disconnected,
}

impl AppSceneState {
    pub const fn is_foreground(self) -> bool {
        matches!(self, Self::ForegroundActive | Self::ForegroundInactive)
    }
}

/// App-level transition derived from per-scene state changes across windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneTransition {
    /// The first activation, while cold-start readers are already running.
    InitialForeground,
    /// Genuine return from background:
    /// at least one scene became `ForegroundActive` while the app was not in
    /// the foreground.
    EnteredForeground,
    /// Last background departure: zero scenes remain in the foreground
    /// (`ForegroundActive` or `ForegroundInactive`).
    LeftForeground,
    /// Transient overlay (`.active -> .inactive -> .active`) or non-last
    /// window backgrounding while another scene stays in the foreground.
    NoAppTransition,
}

/// How the user is currently viewing a paired Remote across all windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RemoteViewingMode {
    /// No scene is in the foreground: stop automatic probes, retries,
    /// discovery, standby, and keepalives.
    Background,
    /// At least one foreground window shows a Session (working, monitoring, or
    /// settled — including a remote Subagent) whose actual origin is this
    /// Remote.
    ActiveViewing,
    /// The app is in the foreground, but no foreground window shows a Session
    /// from this Remote (listings alone, Landing, or a Session on another
    /// Remote).
    ForegroundIdle,
}

/// Classification of one typed [`NetworkPathUpdate`] relative to the prior
/// accepted snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PathChange {
    /// Callback carried a superseded `generation`; ignored completely.
    IgnoredStale,
    /// Semantically identical to the last accepted snapshot; strict no-op.
    NoOp,
    /// Only `is_expensive` or `is_constrained` (Low Data Mode) changed while
    /// connectivity and route stayed identical.
    ConstraintsOnly { low_data_mode: bool },
    /// Connectivity was lost (`has_path == false`).
    ConnectivityLost {
        low_data_mode: bool,
        local_network_denied: bool,
        removed_interfaces: Vec<u32>,
    },
    /// Connectivity returned (`!was_has_path && has_path`).
    ConnectivityRestored {
        low_data_mode: bool,
        removed_interfaces: Vec<u32>,
    },
    /// Connectivity remained satisfied (or initial satisfied snapshot), with a
    /// route, interface, gateway, address-family, VPN, or policy change.
    RouteChanged {
        is_initial: bool,
        low_data_mode: bool,
        local_network_denied: bool,
        removed_interfaces: Vec<u32>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RouteFingerprint {
    has_path: bool,
    interface_signature: String,
    interfaces: Vec<crate::lan_discovery::NetworkInterface>,
    gateways: Vec<String>,
    supports_ipv4: bool,
    supports_ipv6: bool,
    has_vpn: bool,
    unsatisfied_reason: NetworkUnsatisfiedReason,
}

impl RouteFingerprint {
    fn of(update: &NetworkPathUpdate) -> Self {
        let mut interfaces = update.interfaces.clone();
        interfaces.sort();
        let mut gateways = update.gateways.clone();
        gateways.sort();
        Self {
            has_path: update.has_path,
            interface_signature: update.interface_signature.clone(),
            interfaces,
            gateways,
            supports_ipv4: update.supports_ipv4,
            supports_ipv6: update.supports_ipv6,
            has_vpn: update.has_vpn,
            unsatisfied_reason: update.unsatisfied_reason,
        }
    }
}

/// Tracks accepted [`NetworkPathUpdate`] snapshots with monotonic generation
/// fencing.
#[derive(Default)]
pub(crate) struct PathTracker {
    last_generation: u64,
    last_route: Option<RouteFingerprint>,
    last_expensive: bool,
    last_constrained: bool,
}

impl PathTracker {
    pub fn apply(&mut self, update: &NetworkPathUpdate) -> PathChange {
        if update.generation > 0 && update.generation <= self.last_generation {
            return PathChange::IgnoredStale;
        }
        if update.generation > 0 {
            self.last_generation = update.generation;
        }

        let next_route = RouteFingerprint::of(update);
        let next_expensive = update.is_expensive;
        let next_constrained = update.is_constrained;

        let Some(prev_route) = &self.last_route else {
            self.last_route = Some(next_route);
            self.last_expensive = next_expensive;
            self.last_constrained = next_constrained;
            let local_network_denied =
                update.unsatisfied_reason == NetworkUnsatisfiedReason::LocalNetworkDenied;
            if !update.has_path {
                return PathChange::ConnectivityLost {
                    low_data_mode: next_constrained,
                    local_network_denied,
                    removed_interfaces: Vec::new(),
                };
            }
            return PathChange::RouteChanged {
                is_initial: true,
                low_data_mode: next_constrained,
                local_network_denied,
                removed_interfaces: Vec::new(),
            };
        };

        if *prev_route == next_route {
            if self.last_expensive == next_expensive && self.last_constrained == next_constrained {
                return PathChange::NoOp;
            }
            self.last_expensive = next_expensive;
            self.last_constrained = next_constrained;
            return PathChange::ConstraintsOnly {
                low_data_mode: next_constrained,
            };
        }

        let was_has_path = prev_route.has_path;
        let next_indices: HashSet<u32> = next_route
            .interfaces
            .iter()
            .filter(|iface| iface.index != 0)
            .map(|iface| iface.index)
            .collect();
        let removed_interfaces: Vec<u32> = prev_route
            .interfaces
            .iter()
            .filter(|iface| iface.index != 0 && !next_indices.contains(&iface.index))
            .map(|iface| iface.index)
            .collect();

        self.last_route = Some(next_route);
        self.last_expensive = next_expensive;
        self.last_constrained = next_constrained;

        let local_network_denied =
            update.unsatisfied_reason == NetworkUnsatisfiedReason::LocalNetworkDenied;
        if !update.has_path {
            PathChange::ConnectivityLost {
                low_data_mode: next_constrained,
                local_network_denied,
                removed_interfaces,
            }
        } else if !was_has_path {
            PathChange::ConnectivityRestored {
                low_data_mode: next_constrained,
                removed_interfaces,
            }
        } else {
            PathChange::RouteChanged {
                is_initial: false,
                low_data_mode: next_constrained,
                local_network_denied,
                removed_interfaces,
            }
        }
    }
}

#[derive(Default)]
struct WindowVisibility {
    scene_id: Option<String>,
    /// Actual visible session reference (`"<remote_fingerprint>/<session_id>"`),
    /// distinct from the window's Outlook and distinct from `within`.
    visible_session: Option<String>,
}

struct VisibilityState {
    scenes: HashMap<String, AppSceneState>,
    /// Whether the app has an active foreground presence (used to distinguish
    /// overlays from genuine background departure / return).
    scene_foreground: bool,
    /// Whether automatic background work is currently suspended (false until
    /// an explicit background departure occurs, so cold-start Rust tests work
    /// without a synthetic UIKit scene notification).
    backgrounded: bool,
    low_data_mode: bool,
    windows: HashMap<u64, WindowVisibility>,
}

/// Shared device-wide scene, foreground/background, Low Data Mode, and visible
/// session origin tracker across all windows.
pub struct DeviceVisibility {
    state: Mutex<VisibilityState>,
    changes: watch::Sender<u64>,
}

impl Default for DeviceVisibility {
    fn default() -> Self {
        Self::new()
    }
}

impl DeviceVisibility {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(VisibilityState {
                scenes: HashMap::new(),
                scene_foreground: false,
                backgrounded: false,
                low_data_mode: false,
                windows: HashMap::new(),
            }),
            changes: watch::Sender::new(0),
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    pub fn is_backgrounded(&self) -> bool {
        self.lock().backgrounded
    }

    pub fn is_low_data_mode(&self) -> bool {
        self.lock().low_data_mode
    }

    pub fn set_low_data_mode(&self, enabled: bool) {
        let changed = {
            let mut state = self.lock();
            let diff = state.low_data_mode != enabled;
            state.low_data_mode = enabled;
            diff
        };
        if changed {
            self.notify();
        }
    }

    /// Reports a typed per-scene lifecycle transition from Swift.
    ///
    /// - Overlay (`ForegroundActive -> ForegroundInactive -> ForegroundActive`)
    ///   keeps `scene_foreground == true` and returns
    ///   [`SceneTransition::NoAppTransition`].
    /// - Non-last window backgrounding while another scene stays in foreground
    ///   returns [`SceneTransition::NoAppTransition`] while immediately
    ///   excluding the backgrounded window's visible session from active
    ///   viewing.
    /// - Last foreground scene leaving (`Background` or `Disconnected`) returns
    ///   [`SceneTransition::LeftForeground`] and sets `backgrounded = true`.
    /// - First scene entering `ForegroundActive` while `scene_foreground ==
    ///   false` reports initial activation or return from background and clears
    ///   `backgrounded = false`.
    pub fn report_scene_state(&self, scene_id: &str, next: AppSceneState) -> SceneTransition {
        let transition = {
            let mut state = self.lock();
            match next {
                AppSceneState::Disconnected => {
                    state.scenes.remove(scene_id);
                }
                other => {
                    state.scenes.insert(scene_id.to_owned(), other);
                }
            }
            let any_active = state
                .scenes
                .values()
                .any(|s| *s == AppSceneState::ForegroundActive);
            let any_foreground = state.scenes.values().any(|s| s.is_foreground());

            if !state.scene_foreground && any_active {
                state.scene_foreground = true;
                if std::mem::take(&mut state.backgrounded) {
                    SceneTransition::EnteredForeground
                } else {
                    SceneTransition::InitialForeground
                }
            } else if state.scene_foreground && !any_foreground {
                state.scene_foreground = false;
                state.backgrounded = true;
                SceneTransition::LeftForeground
            } else {
                SceneTransition::NoAppTransition
            }
        };
        self.notify();
        transition
    }

    /// Marks foreground entry for direct legacy `came_to_front()` callers.
    pub fn mark_legacy_came_to_front(&self) {
        {
            let mut state = self.lock();
            state.scene_foreground = true;
            state.backgrounded = false;
        }
        self.notify();
    }

    /// Marks last background departure for direct legacy `left_front()` callers.
    pub fn mark_legacy_left_front(&self) {
        {
            let mut state = self.lock();
            state.scenes.clear();
            state.scene_foreground = false;
            state.backgrounded = true;
        }
        self.notify();
    }

    /// Associates window `window_id` with `scene_id` so its foreground status
    /// follows that scene individually across multi-window layouts.
    pub fn bind_window_scene(&self, window_id: u64, scene_id: String) {
        {
            let mut state = self.lock();
            state.windows.entry(window_id).or_default().scene_id = Some(scene_id);
        }
        self.notify();
    }

    /// Records the actual session currently visible in window `window_id`
    /// (`"<remote_fingerprint>/<session_id>"`), or `None` when showing only a
    /// listing or unsubmitted Landing.
    pub fn set_window_visible_session(&self, window_id: u64, session: Option<String>) {
        let changed = {
            let mut state = self.lock();
            let entry = state.windows.entry(window_id).or_default();
            let diff = entry.visible_session != session;
            entry.visible_session = session;
            diff
        };
        if changed {
            self.notify();
        }
    }

    /// Removes window `window_id` when that window is closed/dropped.
    pub fn remove_window(&self, window_id: u64) {
        let removed = self.lock().windows.remove(&window_id).is_some();
        if removed {
            self.notify();
        }
    }

    /// Computes the current viewing mode for the Remote identified by
    /// `remote_fingerprint` across all live foreground windows.
    pub fn viewing_mode(&self, remote_fingerprint: &str) -> RemoteViewingMode {
        let state = self.lock();
        if state.backgrounded {
            return RemoteViewingMode::Background;
        }
        let actively_viewed = state.windows.values().any(|window| {
            Self::window_is_foreground(&state, window)
                && window
                    .visible_session
                    .as_deref()
                    .and_then(session_origin)
                    .is_some_and(|origin| origin == remote_fingerprint)
        });
        if actively_viewed {
            RemoteViewingMode::ActiveViewing
        } else {
            RemoteViewingMode::ForegroundIdle
        }
    }

    /// Expense alone (including ordinary cellular) does not constrain a
    /// session. Losing connectivity or entering Low Data Mode does.
    pub fn wants_backup(&self, origin: &str, online: bool) -> bool {
        online && !self.is_low_data_mode() && self.is_actively_viewing(origin)
    }

    /// Returns whether any foreground window is currently showing a session
    /// whose actual origin is `remote_fingerprint`.
    pub fn is_actively_viewing(&self, remote_fingerprint: &str) -> bool {
        self.viewing_mode(remote_fingerprint) == RemoteViewingMode::ActiveViewing
    }

    /// Returns the distinct Remote fingerprints currently being actively viewed
    /// in any foreground window.
    pub fn active_remote_fingerprints(&self) -> HashSet<String> {
        let state = self.lock();
        if state.backgrounded {
            return HashSet::new();
        }
        state
            .windows
            .values()
            .filter(|window| Self::window_is_foreground(&state, window))
            .filter_map(|window| window.visible_session.as_deref().and_then(session_origin))
            .map(str::to_owned)
            .collect()
    }

    /// Waits until the app is NOT backgrounded (returns immediately if already
    /// in the foreground).
    pub async fn wait_foreground(&self) {
        let mut rx = self.subscribe();
        loop {
            rx.borrow_and_update();
            if !self.is_backgrounded() {
                return;
            }
            if rx.changed().await.is_err() {
                return;
            }
        }
    }

    fn window_is_foreground(state: &VisibilityState, window: &WindowVisibility) -> bool {
        if state.backgrounded {
            return false;
        }
        match window.scene_id.as_deref() {
            Some(scene_id) => match state.scenes.get(scene_id) {
                Some(scene_state) => scene_state.is_foreground(),
                None => !state.backgrounded,
            },
            None => !state.backgrounded,
        }
    }

    fn notify(&self) {
        self.changes.send_modify(|seq| *seq = seq.wrapping_add(1));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VisibilityState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

/// Extracts the Remote fingerprint (actual session origin) from a session
/// reference `"<remote_fingerprint>/<session_id>"`.
pub(crate) fn session_origin(reference: &str) -> Option<&str> {
    let (origin, session) = reference.split_once('/')?;
    if origin.is_empty() || session.is_empty() {
        return None;
    }
    Some(origin)
}

/// Injectable recovery timing parameters for [`RemoteRecovery`].
#[derive(Clone, Copy, Debug)]
pub struct RecoveryTimings {
    /// Time without progress on a suspect surviving path before promoting a
    /// ready replacement (default 500 ms).
    pub promote_after: Duration,
    /// Time after interruption begins before showing `"Reconnecting"` (default
    /// 1 s).
    pub reconnecting_after: Duration,
    /// Per-check health deadline when validating surviving connections (default
    /// 2 s).
    pub check_deadline: Duration,
    /// Active-viewing jittered exponential backoff bounds (default 250 ms – 5 s).
    pub active_retry_initial: Duration,
    pub active_retry_max: Duration,
    /// Foreground-idle jittered exponential backoff bounds (default 2 s – 30 s).
    pub foreground_retry_initial: Duration,
    pub foreground_retry_max: Duration,
    /// Optional fixed equal-jitter fraction in basis points (`0..=10_000`) for
    /// deterministic timing tests (`None` uses OS-seeded randomness).
    pub retry_jitter_bps: Option<u16>,
}

impl Default for RecoveryTimings {
    fn default() -> Self {
        Self {
            promote_after: DEFAULT_PROMOTE_AFTER,
            reconnecting_after: DEFAULT_RECONNECTING_AFTER,
            check_deadline: Duration::from_secs(2),
            active_retry_initial: DEFAULT_ACTIVE_RETRY_INITIAL,
            active_retry_max: DEFAULT_ACTIVE_RETRY_MAX,
            foreground_retry_initial: DEFAULT_FOREGROUND_RETRY_INITIAL,
            foreground_retry_max: DEFAULT_FOREGROUND_RETRY_MAX,
            retry_jitter_bps: None,
        }
    }
}

impl RecoveryTimings {
    fn make_backoff(&self, initial: Duration, max: Duration) -> JitteredBackoff {
        match self.retry_jitter_bps {
            Some(bps) => JitteredBackoff::with_fraction_bps(initial, max, bps),
            None => JitteredBackoff::new(initial, max),
        }
    }
}

/// Reason a per-remote recovery round was requested.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryTriggerKind {
    /// Meaningful route/interface/VPN change or suspected transport break.
    PathOrSuspect,
    /// Genuine return from background or system wake: forces visible sessions
    /// to refresh from authoritative snapshots even when a surviving connection
    /// answers `/health`.
    GenuineWake,
    /// Network connectivity returned (`has_path: false -> true`): bypasses any
    /// active retry backoff.
    ConnectivityRestored,
    /// Explicit user retry ("Try again"): bypasses backoff and remedy blocks.
    ExplicitRetry,
    /// Conditions changed (permission updated, relay login finished, or a
    /// session became visible): wakes a parked/idle-backoff loop.
    ConditionChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RecoverySignal {
    seq: u64,
    kind: RecoveryTriggerKind,
    network_generation: u64,
}

/// Snapshot of a Remote's recovery round completion for coalesced callers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RoundCompletion {
    completed_seq: u64,
    succeeded: bool,
}

/// Shared per-remote context passed to [`RemoteRecovery::spawn`].
pub(crate) struct RecoveryWorkerContext {
    pub relay_changes: watch::Receiver<u64>,
    pub redeemer: Redeemer,
    pub name: String,
    pub fingerprint: String,
    pub transport: Arc<shaman_client::PairingTransport>,
    pub reach: Reach,
    pub visibility: Arc<DeviceVisibility>,
    pub network: Network,
    pub timings: RecoveryTimings,
    pub listing_wanted: Arc<Notify>,
    pub is_remedy_blocked: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// Single authoritative per-remote recovery coordinator shared across all
/// windows (ADR-0123, Spec #1168 Phase 2, #1188).
#[derive(Clone)]
pub(crate) struct RemoteRecovery {
    inner: Arc<RemoteRecoveryInner>,
}

struct RemoteRecoveryInner {
    redeemer: Redeemer,
    signal_seq: AtomicU64,
    signal_tx: watch::Sender<RecoverySignal>,
    completion_tx: watch::Sender<RoundCompletion>,
    snapshot_refresh_tx: watch::Sender<u64>,
    /// Sticky flag set on [`RecoveryTriggerKind::GenuineWake`] so a concurrent
    /// path change superseding an in-flight wake round never drops the required
    /// visible-snapshot refresh and listing reconciliation until a round
    /// actually succeeds (or the app returns to background).
    wake_refresh_pending: AtomicBool,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for RemoteRecoveryInner {
    fn drop(&mut self) {
        if let Some(handle) = self
            .worker
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
        {
            handle.abort();
        }
    }
}

impl RemoteRecovery {
    pub fn spawn(runtime: &Handle, ctx: RecoveryWorkerContext) -> Self {
        let initial_signal = RecoverySignal {
            seq: 0,
            kind: RecoveryTriggerKind::ConditionChanged,
            network_generation: ctx.redeemer.network_generation(),
        };
        let (signal_tx, signal_rx) = watch::channel(initial_signal);
        let (completion_tx, _) = watch::channel(RoundCompletion::default());
        let (snapshot_refresh_tx, _) = watch::channel(0u64);
        let inner = Arc::new(RemoteRecoveryInner {
            redeemer: ctx.redeemer.clone(),
            signal_seq: AtomicU64::new(0),
            signal_tx,
            completion_tx,
            snapshot_refresh_tx,
            wake_refresh_pending: AtomicBool::new(false),
            worker: Mutex::new(None),
        });
        let worker_inner = Arc::downgrade(&inner);
        let worker = runtime.spawn(async move {
            tokio::select! {
                () = follow_packet_viewing(
                    &ctx.redeemer, &ctx.name, &ctx.fingerprint, &ctx.visibility,
                    ctx.network.subscribe(), ctx.relay_changes.clone(),
                ) => {},
                () = run_recovery_worker(worker_inner, &ctx, signal_rx) => {},
            }
        });
        *inner
            .worker
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(worker);
        Self { inner }
    }

    /// Subscribes to forced authoritative snapshot refresh signals for open
    /// Sessions on this Remote (fired on genuine return / wake even when a
    /// surviving connection answers `/health`).
    pub fn snapshot_refresh(&self) -> watch::Receiver<u64> {
        self.inner.snapshot_refresh_tx.subscribe()
    }

    /// Requests recovery for this Remote, coalescing onto any in-flight round
    /// for the same `network_generation` without extending interruption
    /// deadlines. Returns the monotonic trigger sequence number.
    pub fn trigger(&self, kind: RecoveryTriggerKind) -> u64 {
        if kind == RecoveryTriggerKind::GenuineWake {
            self.inner
                .wake_refresh_pending
                .store(true, Ordering::Release);
        }
        let seq = self.inner.signal_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let network_generation = self.inner.redeemer.network_generation();
        self.inner.signal_tx.send_replace(RecoverySignal {
            seq,
            kind,
            network_generation,
        });
        seq
    }

    /// Requests recovery and waits until the coalesced round covering this
    /// trigger completes (or `timeout` elapses), returning whether the round
    /// established or validated a usable connection.
    pub async fn trigger_and_wait(&self, kind: RecoveryTriggerKind, timeout: Duration) -> bool {
        let seq = self.trigger(kind);
        let mut done = self.inner.completion_tx.subscribe();
        let waiting = async move {
            loop {
                let current = *done.borrow_and_update();
                if current.completed_seq >= seq {
                    return current.succeeded;
                }
                if done.changed().await.is_err() {
                    return false;
                }
            }
        };
        tokio::time::timeout(timeout, waiting)
            .await
            .unwrap_or(false)
    }
}

fn publish_completion(
    inner: &std::sync::Weak<RemoteRecoveryInner>,
    completed_seq: u64,
    succeeded: bool,
) {
    if let Some(inner) = inner.upgrade() {
        inner.completion_tx.send_replace(RoundCompletion {
            completed_seq,
            succeeded,
        });
    }
}

// Keep demand independent of a potentially blocked health check. All
// windows report into this one origin-specific visibility snapshot.
pub async fn follow_packet_viewing(
    redeemer: &Redeemer,
    name: &str,
    origin: &str,
    device: &DeviceVisibility,
    mut network: watch::Receiver<bool>,
    mut logins: watch::Receiver<u64>,
) {
    let mut visibility = device.subscribe();
    let mut installed = redeemer.packet_changes();
    let mut connections = redeemer.connectivity_changes();
    let mut offers = redeemer.told_changes();
    loop {
        let online = *network.borrow_and_update();
        use shaman_pairing::PhonePacketDemand;
        let demand = match device.viewing_mode(origin) {
            RemoteViewingMode::Background => PhonePacketDemand::Suspended,
            _ if !online => PhonePacketDemand::Suspended,
            _ if device.is_low_data_mode() => PhonePacketDemand::LowData,
            RemoteViewingMode::ForegroundIdle => PhonePacketDemand::Listing,
            RemoteViewingMode::ActiveViewing => PhonePacketDemand::Viewing,
        };
        redeemer.update_phone_demand(name, origin, demand);
        let changed = tokio::select! {
            res = visibility.changed() => res,
            res = network.changed() => res,
            res = installed.changed() => res,
            res = connections.changed() => res,
            res = offers.changed() => res,
            res = logins.changed() => res,
        };
        if changed.is_err() {
            return;
        }
    }
}

async fn run_recovery_worker(
    inner: std::sync::Weak<RemoteRecoveryInner>,
    ctx: &RecoveryWorkerContext,
    mut signal_rx: watch::Receiver<RecoverySignal>,
) {
    let mut visibility_rx = ctx.visibility.subscribe();
    let mut network_rx = ctx.network.subscribe();
    let mut active_backoff = ctx.timings.make_backoff(
        ctx.timings.active_retry_initial,
        ctx.timings.active_retry_max,
    );
    let mut idle_backoff = ctx.timings.make_backoff(
        ctx.timings.foreground_retry_initial,
        ctx.timings.foreground_retry_max,
    );
    let mut last_handled_seq: u64 = 0;
    let mut retry_pending = false;
    let mut standing_rx = ctx.reach.standing();
    // How many answers the Remote had given as the last round ended.
    let mut answers_at_last_round = None;

    loop {
        // 1. Wait until we either have a new trigger, a scheduled retry, or a
        //    Remote that reads Unreachable with no round run since it last
        //    answered. Every reader parks while it does, so one that never
        //    asked for recovery first, such as a listing whose stream dropped
        //    before its first snapshot, would leave it to nobody. A first
        //    connection that is only slow is left to finish.
        let mut current_signal = *signal_rx.borrow_and_update();
        let unreachable = matches!(
            *standing_rx.borrow_and_update(),
            ConnectionStanding::Unreachable(_)
        );
        let unattended = unreachable && answers_at_last_round != Some(ctx.reach.noted().0);
        if current_signal.seq <= last_handled_seq && !retry_pending && !unattended {
            tokio::select! {
                res = signal_rx.changed() => if res.is_err() { return; },
                res = standing_rx.changed() => {
                    if res.is_err() {
                        return;
                    }
                    continue;
                }
            }
            current_signal = *signal_rx.borrow_and_update();
        }

        let explicit = current_signal.seq > last_handled_seq
            && current_signal.kind == RecoveryTriggerKind::ExplicitRetry;
        let genuine_wake = current_signal.seq > last_handled_seq
            && current_signal.kind == RecoveryTriggerKind::GenuineWake;
        let bypassed_backoff = current_signal.seq > last_handled_seq
            && matches!(
                current_signal.kind,
                RecoveryTriggerKind::ExplicitRetry
                    | RecoveryTriggerKind::ConnectivityRestored
                    | RecoveryTriggerKind::GenuineWake
                    | RecoveryTriggerKind::PathOrSuspect
            );
        if bypassed_backoff {
            active_backoff.reset();
            idle_backoff.reset();
        }

        // 2. Gate on network availability: lost connectivity pauses dials immediately.
        if !ctx.network.has_path() {
            last_handled_seq = last_handled_seq.max(current_signal.seq);
            retry_pending = false;
            ctx.reach.unreached(Unreached::NoNetwork);
            publish_completion(&inner, last_handled_seq, false);
            tokio::select! {
                res = signal_rx.changed() => if res.is_err() { return; },
                res = network_rx.changed() => if res.is_err() { return; },
            }
            continue;
        }

        // 3. Gate on foreground presence: NO background probes or retries.
        let mode = ctx.visibility.viewing_mode(&ctx.fingerprint);
        if mode == RemoteViewingMode::Background && !explicit {
            last_handled_seq = last_handled_seq.max(current_signal.seq);
            retry_pending = false;
            if let Some(inner_arc) = inner.upgrade() {
                inner_arc
                    .wake_refresh_pending
                    .store(false, Ordering::Release);
            }
            publish_completion(&inner, last_handled_seq, false);
            tokio::select! {
                res = signal_rx.changed() => if res.is_err() { return; },
                res = visibility_rx.changed() => if res.is_err() { return; },
            }
            continue;
        }

        // 4. Gate on user-remedy blocks (local network denied on local-only,
        //    relay login needed/wrong account on relay-only, Behind): suspend
        //    futile retries until conditions change or user retries explicitly.
        if (ctx.is_remedy_blocked)() && !explicit && !genuine_wake {
            last_handled_seq = last_handled_seq.max(current_signal.seq);
            retry_pending = false;
            publish_completion(&inner, last_handled_seq, false);
            tokio::select! {
                res = signal_rx.changed() => if res.is_err() { return; },
                res = visibility_rx.changed() => if res.is_err() { return; },
            }
            continue;
        }

        // 5. Execute ONE coalesced recovery round for the current network generation.
        let round_gen = ctx.redeemer.network_generation();
        let mut round_seq = current_signal.seq;
        retry_pending = false;

        if inner.upgrade().is_none() {
            return;
        }

        // Start interruption clock without extending any existing deadline.
        ctx.reach.begin_interruption();
        ctx.reach.begin_check();

        shaman_pairing::traversal_event!(
            "phone recovery server={:.8} trigger={:?} network={round_gen} seq={round_seq}",
            ctx.fingerprint,
            current_signal.kind
        );
        let round_fut = ctx.redeemer.validate_or_replace_connection(
            &ctx.name,
            Some(round_gen),
            ctx.timings.promote_after,
            ctx.timings.check_deadline,
        );
        tokio::pin!(round_fut);

        enum RoundResult {
            Completed(Result<ConnectionCheckOrReplaceOutcome, PairingFailure>),
            SupersededNewGeneration,
            InterruptedBackground,
            InterruptedNoNetwork,
        }

        let round_result = loop {
            tokio::select! {
                res = &mut round_fut => break RoundResult::Completed(res),
                changed = signal_rx.changed() => {
                    if changed.is_err() {
                        ctx.reach.end_check();
                        return;
                    }
                    let next = *signal_rx.borrow_and_update();
                    round_seq = round_seq.max(next.seq);
                    // Coalesce same-generation PathOrSuspect/ConditionChanged
                    // bursts without restarting or extending interruption
                    // deadlines; supersede any hanging in-flight dial
                    // immediately when a newer network generation, explicit
                    // retry, genuine wake, or restored connectivity arrives.
                    let supersedes = next.network_generation != round_gen
                        || matches!(
                            next.kind,
                            RecoveryTriggerKind::ExplicitRetry
                                | RecoveryTriggerKind::GenuineWake
                                | RecoveryTriggerKind::ConnectivityRestored
                        );
                    if supersedes {
                        break RoundResult::SupersededNewGeneration;
                    }
                }
                changed = network_rx.changed() => {
                    if changed.is_err() {
                        ctx.reach.end_check();
                        return;
                    }
                    if !*network_rx.borrow_and_update() {
                        break RoundResult::InterruptedNoNetwork;
                    }
                }
                changed = visibility_rx.changed() => {
                    if changed.is_err() {
                        ctx.reach.end_check();
                        return;
                    }
                    visibility_rx.borrow_and_update();
                    if ctx.visibility.viewing_mode(&ctx.fingerprint) == RemoteViewingMode::Background
                        && !explicit
                    {
                        break RoundResult::InterruptedBackground;
                    }
                }
            }
        };

        ctx.reach.end_check();
        answers_at_last_round = Some(ctx.reach.noted().0);

        match round_result {
            RoundResult::SupersededNewGeneration => {
                // Abandon any hanging in-flight dial on the superseded round
                // and immediately start a fresh round WITHOUT extending the
                // interruption clock or dropping sticky `wake_refresh_pending`!
                if let Some(client) = ctx.redeemer.client_of(&ctx.name) {
                    client.abandon_in_flight_dial();
                }
                retry_pending = true;
                continue;
            }
            RoundResult::InterruptedNoNetwork => {
                last_handled_seq = last_handled_seq.max(round_seq);
                ctx.reach.unreached(Unreached::NoNetwork);
                publish_completion(&inner, last_handled_seq, false);
                continue;
            }
            RoundResult::InterruptedBackground => {
                last_handled_seq = last_handled_seq.max(round_seq);
                if let Some(inner_arc) = inner.upgrade() {
                    inner_arc
                        .wake_refresh_pending
                        .store(false, Ordering::Release);
                }
                publish_completion(&inner, last_handled_seq, false);
                continue;
            }
            RoundResult::Completed(Ok(ConnectionCheckOrReplaceOutcome::Survived { .. }))
            | RoundResult::Completed(Ok(ConnectionCheckOrReplaceOutcome::Replaced { .. })) => {
                last_handled_seq = last_handled_seq.max(round_seq);
                active_backoff.reset();
                idle_backoff.reset();
                ctx.reach.answered();
                if let Some(inner_arc) = inner.upgrade() {
                    if inner_arc.wake_refresh_pending.swap(false, Ordering::AcqRel) {
                        // Visible sessions get authoritative snapshot refresh
                        // FIRST (even when a surviving connection passed
                        // `/health`), then listings reconcile too (ADR-0123).
                        inner_arc
                            .snapshot_refresh_tx
                            .send_modify(|v| *v = v.wrapping_add(1));
                        tokio::task::yield_now().await;
                        ctx.listing_wanted.notify_one();
                    }
                    ctx.transport.say_try_now();
                    inner_arc.completion_tx.send_replace(RoundCompletion {
                        completed_seq: last_handled_seq,
                        succeeded: true,
                    });
                }
                continue;
            }
            RoundResult::Completed(Ok(ConnectionCheckOrReplaceOutcome::StaleSuperseded)) => {
                // Another network/pairing change landed concurrently; loop
                // without extending the interruption clock or clearing
                // `wake_refresh_pending`.
                if ctx.network.has_path()
                    && ctx.visibility.viewing_mode(&ctx.fingerprint)
                        != RemoteViewingMode::Background
                {
                    retry_pending = true;
                } else {
                    last_handled_seq = last_handled_seq.max(round_seq);
                    publish_completion(&inner, last_handled_seq, false);
                }
                continue;
            }
            RoundResult::Completed(Err(failure)) => {
                last_handled_seq = last_handled_seq.max(round_seq);
                let definitive_stop = if let Some(behind) = Behind::of_code(failure.code) {
                    ctx.reach.answered();
                    ctx.reach.found_behind(Some(behind));
                    true
                } else if matches!(
                    failure.code,
                    SessionErrorCode::PairingAuthenticationFailed
                        | SessionErrorCode::RemoteNotFound
                ) {
                    true
                } else {
                    ctx.reach.unreached(ctx.network.unreached());
                    false
                };

                publish_completion(&inner, last_handled_seq, false);

                if definitive_stop || !ctx.network.has_path() || (ctx.is_remedy_blocked)() {
                    continue;
                }

                // 6. Schedule jittered exponential retry based on viewing mode:
                //    - ActiveViewing: 250 ms – 5 s
                //    - ForegroundIdle: 2 s – 30 s
                //    - Background: do NOT schedule a retry.
                let mode_now = ctx.visibility.viewing_mode(&ctx.fingerprint);
                let delay = match mode_now {
                    RemoteViewingMode::Background => continue,
                    RemoteViewingMode::ActiveViewing => active_backoff.next(),
                    RemoteViewingMode::ForegroundIdle => idle_backoff.next(),
                };
                let sleep = tokio::time::sleep(delay);
                tokio::pin!(sleep);

                loop {
                    tokio::select! {
                        () = &mut sleep => {
                            retry_pending = true;
                            break;
                        }
                        changed = signal_rx.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            let next = *signal_rx.borrow_and_update();
                            let bypass = matches!(
                                next.kind,
                                RecoveryTriggerKind::ExplicitRetry
                                    | RecoveryTriggerKind::ConnectivityRestored
                                    | RecoveryTriggerKind::GenuineWake
                            ) || ctx.redeemer.network_generation() != round_gen;
                            if bypass {
                                // Explicit retry, restored connectivity, genuine
                                // wake, or a new network generation bypasses
                                // backoff immediately (ADR-0123).
                                break;
                            }
                            // Same-generation suspect/stream-drop noise while
                            // already backing off on this broken path coalesces
                            // without bypassing the active/idle retry schedule.
                            last_handled_seq = last_handled_seq.max(next.seq);
                            publish_completion(&inner, last_handled_seq, false);
                        }
                        changed = network_rx.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            if !*network_rx.borrow_and_update() {
                                ctx.reach.unreached(Unreached::NoNetwork);
                                break;
                            }
                        }
                        changed = visibility_rx.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            visibility_rx.borrow_and_update();
                            let next_mode = ctx.visibility.viewing_mode(&ctx.fingerprint);
                            if next_mode == RemoteViewingMode::Background {
                                // Stop background retries immediately!
                                break;
                            }
                            if mode_now == RemoteViewingMode::ForegroundIdle
                                && next_mode == RemoteViewingMode::ActiveViewing
                            {
                                // A foreground window started viewing a session
                                // on this Remote: do not wait out a long idle
                                // backoff!
                                active_backoff.reset();
                                retry_pending = true;
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Coordinates visible-session priority when recovering multiple Remotes on
/// genuine foreground return or system wake (ADR-0123).
///
/// Active-viewing Remotes are recovered (and their visible sessions refreshed
/// from authoritative snapshots) FIRST; foreground-idle Remotes follow
/// immediately after.
pub(crate) async fn wake_with_visible_priority(
    remotes: Vec<(String, RemoteRecovery)>,
    visibility: &DeviceVisibility,
    priority_budget: Duration,
) {
    let active_origins = visibility.active_remote_fingerprints();
    let (visible, idle): (Vec<_>, Vec<_>) = remotes
        .into_iter()
        .partition(|(fingerprint, _)| active_origins.contains(fingerprint));

    if !visible.is_empty() {
        let priority_futs = visible.iter().map(|(_, recovery)| {
            recovery.trigger_and_wait(RecoveryTriggerKind::GenuineWake, priority_budget)
        });
        let _ = futures_util::future::join_all(priority_futs).await;
    }

    for (_, recovery) in idle {
        recovery.trigger(RecoveryTriggerKind::GenuineWake);
    }
}

/// Optional helper hook for tests to await a Notify with a clean timeout.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan_discovery::{NetworkInterface, NetworkInterfaceKind};

    fn path(generation: u64, has_path: bool, sig: &str) -> NetworkPathUpdate {
        NetworkPathUpdate {
            generation,
            has_path,
            interface_signature: sig.to_owned(),
            interfaces: if has_path {
                vec![NetworkInterface {
                    index: 14,
                    name: "en0".to_owned(),
                    kind: NetworkInterfaceKind::Wifi,
                    is_vpn: false,
                }]
            } else {
                Vec::new()
            },
            gateways: vec!["192.168.1.1".to_owned()],
            supports_ipv4: has_path,
            supports_ipv6: false,
            has_vpn: false,
            is_expensive: false,
            is_constrained: false,
            unsatisfied_reason: NetworkUnsatisfiedReason::None,
        }
    }

    #[tokio::test]
    async fn a_remote_lost_before_any_reader_asked_for_recovery_is_recovered_once() {
        let directory = tempfile::tempdir().unwrap();
        let redeemer = Redeemer::new(
            directory.path(),
            shaman_pairing::PairingProtocol::CURRENT,
            Arc::new(shaman_pairing::GivenIdentity(
                shaman_pairing::IdentityMaterial::fresh(),
            )),
            shaman_pairing::RedeemerTimings::default(),
        )
        .unwrap();
        let network = Network::default();
        let reach = Reach::new(
            Handle::current(),
            Duration::from_secs(60),
            Duration::from_secs(60),
            network.clone(),
        );
        let (_relays, relay_changes) = watch::channel(0);
        let recovery = RemoteRecovery::spawn(
            &Handle::current(),
            RecoveryWorkerContext {
                relay_changes,
                transport: Arc::new(shaman_client::PairingTransport::new(
                    redeemer.clone(),
                    "desk",
                )),
                redeemer,
                name: "desk".to_owned(),
                fingerprint: "desk-key".to_owned(),
                reach: reach.clone(),
                visibility: Arc::new(DeviceVisibility::new()),
                network,
                timings: RecoveryTimings::default(),
                listing_wanted: Arc::new(Notify::new()),
                is_remedy_blocked: Arc::new(|| false),
            },
        );
        let mut rounds = recovery.inner.completion_tx.subscribe();

        // Nothing calls `trigger`: a request merely failed by every way. No
        // Remote is held by that name, so a round ends without a retry.
        for _ in 0..2 {
            reach.unreached(Unreached::NoWay);
            tokio::time::timeout(Duration::from_secs(5), rounds.changed())
                .await
                .expect("the worker recovers it unasked")
                .unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(50), rounds.changed())
                    .await
                    .is_err(),
                "one loss is one round"
            );
            reach.answered();
        }
    }

    #[test]
    fn path_tracker_fences_stale_generations_detects_vpn_loss_families_constraints_and_policy() {
        let mut tracker = PathTracker::default();

        // Initial Wi-Fi snapshot.
        let initial = path(1, true, "en0:14:wifi");
        assert!(matches!(
            tracker.apply(&initial),
            PathChange::RouteChanged {
                is_initial: true,
                low_data_mode: false,
                ..
            }
        ));

        // Identical state with newer generation is a strict no-op.
        let same = path(2, true, "en0:14:wifi");
        assert_eq!(tracker.apply(&same), PathChange::NoOp);

        // Stale out-of-order generation is ignored completely.
        let mut stale = path(1, false, "");
        stale.unsatisfied_reason = NetworkUnsatisfiedReason::NotAvailable;
        assert_eq!(tracker.apply(&stale), PathChange::IgnoredStale);

        // Low Data Mode (is_constrained) change alone is ConstraintsOnly.
        let mut constrained = path(3, true, "en0:14:wifi");
        constrained.is_constrained = true;
        assert_eq!(
            tracker.apply(&constrained),
            PathChange::ConstraintsOnly {
                low_data_mode: true
            }
        );

        // VPN gained while satisfied -> RouteChanged.
        let mut with_vpn = constrained.clone();
        with_vpn.generation = 4;
        with_vpn.has_vpn = true;
        with_vpn.interfaces.push(NetworkInterface {
            index: 22,
            name: "utun3".to_owned(),
            kind: NetworkInterfaceKind::Other,
            is_vpn: true,
        });
        assert!(matches!(
            tracker.apply(&with_vpn),
            PathChange::RouteChanged {
                is_initial: false,
                low_data_mode: true,
                ..
            }
        ));

        // VPN lost while still satisfied -> RouteChanged + removed_interfaces includes utun3 (22)!
        let mut vpn_lost = constrained.clone();
        vpn_lost.generation = 5;
        assert_eq!(
            tracker.apply(&vpn_lost),
            PathChange::RouteChanged {
                is_initial: false,
                low_data_mode: true,
                local_network_denied: false,
                removed_interfaces: vec![22],
            }
        );

        // Address family change (IPv6 gained while satisfied) -> RouteChanged.
        let mut ipv6 = vpn_lost.clone();
        ipv6.generation = 6;
        ipv6.supports_ipv6 = true;
        assert!(matches!(
            tracker.apply(&ipv6),
            PathChange::RouteChanged {
                is_initial: false,
                ..
            }
        ));

        // Gateway/route change on same interface -> RouteChanged.
        let mut new_gw = ipv6.clone();
        new_gw.generation = 7;
        new_gw.gateways = vec!["10.0.0.1".to_owned()];
        assert!(matches!(
            tracker.apply(&new_gw),
            PathChange::RouteChanged {
                is_initial: false,
                ..
            }
        ));

        // Connectivity lost with localNetworkDenied policy failure -> ConnectivityLost.
        let mut denied = path(8, false, "");
        denied.unsatisfied_reason = NetworkUnsatisfiedReason::LocalNetworkDenied;
        assert_eq!(
            tracker.apply(&denied),
            PathChange::ConnectivityLost {
                low_data_mode: false,
                local_network_denied: true,
                removed_interfaces: vec![14],
            }
        );

        // Connectivity restored -> ConnectivityRestored.
        let restored = path(9, true, "pdp_ip0:5:cellular");
        assert!(matches!(
            tracker.apply(&restored),
            PathChange::ConnectivityRestored { .. }
        ));
    }

    #[test]
    fn shared_backup_follows_the_last_visible_origin_and_network_policy() {
        let vis = DeviceVisibility::new();
        let mut tracker = PathTracker::default();
        let mut cell = path(1, true, "pdp_ip0:5:cellular");
        cell.is_expensive = true;
        cell.interfaces[0].kind = NetworkInterfaceKind::Cellular;
        cell.interfaces[0].name = "pdp_ip0".into();
        cell.interfaces[0].index = 5;
        assert!(matches!(
            tracker.apply(&cell),
            PathChange::RouteChanged {
                low_data_mode: false,
                ..
            }
        ));
        for id in 1..=2 {
            let scene = format!("scene-{id}");
            vis.report_scene_state(&scene, AppSceneState::ForegroundActive);
            vis.bind_window_scene(id, scene);
            vis.set_window_visible_session(id, Some(format!("origin/{id}")));
        }
        vis.remove_window(1);
        vis.report_scene_state("scene-2", AppSceneState::ForegroundInactive);
        assert!(vis.wants_backup("origin", true));
        assert!(!vis.wants_backup("listing", true));
        assert!(!vis.wants_backup("origin", false));
        vis.set_low_data_mode(true);
        assert!(!vis.wants_backup("origin", true));
        vis.set_low_data_mode(false);
        assert!(vis.wants_backup("origin", true));
        vis.report_scene_state("scene-2", AppSceneState::Background);
        assert!(!vis.wants_backup("origin", true));
        vis.report_scene_state("scene-2", AppSceneState::ForegroundActive);
        assert!(vis.wants_backup("origin", true));
        vis.remove_window(2);
        assert!(!vis.wants_backup("origin", true));
    }

    #[test]
    fn visibility_distinguishes_overlays_multi_window_background_settled_readers_and_remote_subagents()
     {
        let vis = DeviceVisibility::new();

        // Initial activation on scene-1.
        assert_eq!(
            vis.report_scene_state("scene-1", AppSceneState::ForegroundInactive),
            SceneTransition::NoAppTransition
        );
        assert_eq!(
            vis.report_scene_state("scene-1", AppSceneState::ForegroundActive),
            SceneTransition::InitialForeground
        );
        assert!(!vis.is_backgrounded());

        // Listing alone is ForegroundIdle.
        vis.bind_window_scene(1, "scene-1".to_owned());
        vis.set_window_visible_session(1, None);
        assert_eq!(
            vis.viewing_mode("workstation-key"),
            RemoteViewingMode::ForegroundIdle
        );

        // Viewing a settled session counts as ActiveViewing.
        vis.set_window_visible_session(1, Some("workstation-key/7".to_owned()));
        assert_eq!(
            vis.viewing_mode("workstation-key"),
            RemoteViewingMode::ActiveViewing
        );
        assert_eq!(
            vis.viewing_mode("homelab-key"),
            RemoteViewingMode::ForegroundIdle
        );

        // Viewing a remote subagent counts its actual origin (homelab-key), NOT
        // the tree's outlook (workstation-key).
        vis.set_window_visible_session(1, Some("homelab-key/12.7".to_owned()));
        assert_eq!(
            vis.viewing_mode("homelab-key"),
            RemoteViewingMode::ActiveViewing
        );
        assert_eq!(
            vis.viewing_mode("workstation-key"),
            RemoteViewingMode::ForegroundIdle
        );

        // System overlay (.active -> .inactive -> .active) does NOT leave
        // foreground or trigger genuine return.
        assert_eq!(
            vis.report_scene_state("scene-1", AppSceneState::ForegroundInactive),
            SceneTransition::NoAppTransition
        );
        assert_eq!(
            vis.viewing_mode("homelab-key"),
            RemoteViewingMode::ActiveViewing,
            "active viewing continues beneath a transient system overlay"
        );
        assert_eq!(
            vis.report_scene_state("scene-1", AppSceneState::ForegroundActive),
            SceneTransition::NoAppTransition
        );

        // Second window opens on workstation-key.
        assert_eq!(
            vis.report_scene_state("scene-2", AppSceneState::ForegroundActive),
            SceneTransition::NoAppTransition
        );
        vis.bind_window_scene(2, "scene-2".to_owned());
        vis.set_window_visible_session(2, Some("workstation-key/1".to_owned()));
        assert_eq!(
            vis.viewing_mode("workstation-key"),
            RemoteViewingMode::ActiveViewing
        );
        assert_eq!(
            vis.viewing_mode("homelab-key"),
            RemoteViewingMode::ActiveViewing
        );

        // Scene-1 backgrounds while scene-2 stays foreground: NOT last
        // background departure, and scene-1's remote drops to ForegroundIdle.
        assert_eq!(
            vis.report_scene_state("scene-1", AppSceneState::Background),
            SceneTransition::NoAppTransition
        );
        assert!(!vis.is_backgrounded());
        assert_eq!(
            vis.viewing_mode("homelab-key"),
            RemoteViewingMode::ForegroundIdle
        );
        assert_eq!(
            vis.viewing_mode("workstation-key"),
            RemoteViewingMode::ActiveViewing
        );

        // Scene-2 backgrounds -> LAST background departure!
        assert_eq!(
            vis.report_scene_state("scene-2", AppSceneState::Background),
            SceneTransition::LeftForeground
        );
        assert!(vis.is_backgrounded());
        assert_eq!(
            vis.viewing_mode("workstation-key"),
            RemoteViewingMode::Background
        );
        assert_eq!(
            vis.viewing_mode("homelab-key"),
            RemoteViewingMode::Background
        );

        // Genuine return on scene-2.
        assert_eq!(
            vis.report_scene_state("scene-2", AppSceneState::ForegroundInactive),
            SceneTransition::NoAppTransition
        );
        assert_eq!(
            vis.report_scene_state("scene-2", AppSceneState::ForegroundActive),
            SceneTransition::EnteredForeground
        );
        assert!(!vis.is_backgrounded());
        assert_eq!(
            vis.viewing_mode("workstation-key"),
            RemoteViewingMode::ActiveViewing
        );

        // Disconnecting the last foreground scene also triggers LeftForeground.
        assert_eq!(
            vis.report_scene_state("scene-2", AppSceneState::Disconnected),
            SceneTransition::LeftForeground
        );
        assert!(vis.is_backgrounded());
    }
}
