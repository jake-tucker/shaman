//! Shared passive remote network topology subscription hub for the iPhone thin
//! client (Spec #1276 Phase 4, #1250, #1251, #1295, #1296, #1298, #1299, #1303).
//!
//! Invariants:
//! - Maintains at most ONE upstream SSE subscription per distinct paired
//!   outgoing server across all open foreground network maps.
//! - Uses ONLY already-open authenticated outgoing connections
//!   (`Redeemer::open_existing_network_topology_events` and
//!   `Redeemer::fetch_existing_network_topology_connection_details`); never
//!   dials, probes, wakes, starts recovery, upgrades, or adds viewing demand.
//! - Rejects superseded snapshots, non-monotonic sequence numbers, and late
//!   detail replies after revocation, withdrawal, staleness, replacement,
//!   backgrounding, or last foreground map departure.
//! - Cancels every upstream subscription and purges all remote topology,
//!   connections, history, and temporary `detail_ref`s as soon as the last
//!   foreground map closes or the app genuinely leaves the foreground.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use shaman_identity::Fingerprint;
use shaman_pairing::{
    ExistingTopologyDetailFetch, ExistingTopologyFetch, ExistingTopologyStreamOpen,
    NetworkTopologyStreamItem, Redeemer,
};
use shaman_protocol::{
    DEFAULT_REMOTE_TOPOLOGY_EXPIRE_AFTER, DEFAULT_REMOTE_TOPOLOGY_MAX_STAGGER_DELAY,
    DEFAULT_REMOTE_TOPOLOGY_STAGGER_STEP, DEFAULT_REMOTE_TOPOLOGY_STALE_AFTER,
    DisclosedConnectionDetail, DisclosedConnectionRef, DisclosedDirection,
    NETWORK_TOPOLOGY_DETAILS_SINCE, NETWORK_TOPOLOGY_LIVE_CONNECTIONS_SINCE, NetworkTopologyEvent,
    NetworkTopologySnapshot, NetworkTopologyWithdrawalReason, RemoteConnectionDetailStatus,
    RemoteNetworkTopologySnapshot, RemoteTopologyReport, ReporterCoverage, ReporterCoverageState,
};
use tokio::{
    sync::{Notify, mpsc, watch},
    task::JoinHandle,
};

use crate::remotes::Remotes;

type ViewerConnKey = (DisclosedDirection, String, String);

/// Injectable timing configuration for [`ThinRemoteTopologyHub`] (production
/// defaults match `#1250` / `#1296`; tests inject millisecond-scale values).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ThinRemoteTopologyTimings {
    pub stale_after: Duration,
    pub expire_after: Duration,
    pub stagger_step: Duration,
    pub max_stagger_delay: Duration,
}

impl Default for ThinRemoteTopologyTimings {
    fn default() -> Self {
        Self {
            stale_after: DEFAULT_REMOTE_TOPOLOGY_STALE_AFTER,
            expire_after: DEFAULT_REMOTE_TOPOLOGY_EXPIRE_AFTER,
            stagger_step: DEFAULT_REMOTE_TOPOLOGY_STAGGER_STEP,
            max_stagger_delay: DEFAULT_REMOTE_TOPOLOGY_MAX_STAGGER_DELAY,
        }
    }
}

/// Encodes a viewer-scoped opaque lookup key for on-demand remote connection
/// detail reveal. Never carries a raw `detail_ref` token.
pub(crate) fn encode_detail_target_id(
    reporter_fingerprint: &str,
    direction: DisclosedDirection,
    peer_fingerprint: &str,
    connection_id: &str,
) -> String {
    let dir = match direction {
        DisclosedDirection::Outgoing => "out",
        DisclosedDirection::Incoming => "in",
        DisclosedDirection::Unknown => "unk",
    };
    format!("remote-detail|{reporter_fingerprint}|{dir}|{peer_fingerprint}|{connection_id}")
}

/// Decodes a viewer-scoped lookup key produced by [`encode_detail_target_id`].
pub(crate) fn decode_detail_target_id(
    target_id: &str,
) -> Option<(String, DisclosedDirection, String, String)> {
    let mut parts = target_id.splitn(5, '|');
    if parts.next()? != "remote-detail" {
        return None;
    }
    let reporter_fingerprint = parts.next()?.to_owned();
    let dir = match parts.next()? {
        "out" => DisclosedDirection::Outgoing,
        "in" => DisclosedDirection::Incoming,
        "unk" => DisclosedDirection::Unknown,
        _ => return None,
    };
    let peer_fingerprint = parts.next()?.to_owned();
    let connection_id = parts.next()?.to_owned();
    if reporter_fingerprint.is_empty() || peer_fingerprint.is_empty() || connection_id.is_empty() {
        return None;
    }
    Some((reporter_fingerprint, dir, peer_fingerprint, connection_id))
}

#[derive(Clone, Debug)]
struct ReporterDetailRefState {
    generation: u64,
    supports_details: bool,
    stale: bool,
    coverage_state: ReporterCoverageState,
    live_connections: HashSet<ViewerConnKey>,
    refs: HashMap<ViewerConnKey, String>,
}

#[derive(Default)]
struct LiveDetailRefStore {
    by_reporter: HashMap<String, ReporterDetailRefState>,
}

enum TakeDetailRefOutcome {
    Ready { generation: u64, detail_ref: String },
    Status(RemoteConnectionDetailStatus),
}

struct SharedHubControl {
    watcher_count: usize,
    backgrounded: bool,
    task: Option<JoinHandle<()>>,
    tx: watch::Sender<RemoteNetworkTopologySnapshot>,
    live_refs: Arc<Mutex<LiveDetailRefStore>>,
    reconcile_notify: Arc<Notify>,
    redeemer: Redeemer,
    remotes: Remotes,
    runtime: tokio::runtime::Handle,
    timings: ThinRemoteTopologyTimings,
}

impl SharedHubControl {
    fn should_run(&self) -> bool {
        self.watcher_count > 0 && !self.backgrounded
    }

    fn sync_task(&mut self) {
        if self.should_run() {
            if self.task.is_none() {
                let tx = self.tx.clone();
                let live_refs = Arc::clone(&self.live_refs);
                let reconcile_notify = Arc::clone(&self.reconcile_notify);
                let redeemer = self.redeemer.clone();
                let remotes = self.remotes.clone();
                let timings = self.timings;
                let handle = self.runtime.spawn(async move {
                    run_thin_topology_hub(
                        redeemer,
                        remotes,
                        reconcile_notify,
                        tx,
                        live_refs,
                        timings,
                    )
                    .await;
                });
                self.task = Some(handle);
            } else {
                self.reconcile_notify.notify_one();
            }
        } else {
            self.stop_and_clear();
        }
    }

    fn stop_and_clear(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.live_refs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .by_reporter
            .clear();
        let next_rev = self.tx.borrow().revision.saturating_add(1);
        let _ = self.tx.send(RemoteNetworkTopologySnapshot {
            server_epoch: 0,
            revision: next_rev,
            coverage: Vec::new(),
            reports: Vec::new(),
        });
    }
}

/// Shared passive remote topology hub owned by `ThinClient`.
pub(crate) struct ThinRemoteTopologyHub {
    control: Arc<Mutex<SharedHubControl>>,
}

/// RAII guard for one open foreground network map watcher. Dropping the last
/// guard immediately cancels all upstream reporter subscriptions and clears
/// all remote topology, details, history, and temporary references.
pub(crate) struct RemoteTopologyWatcherGuard {
    control: Arc<Mutex<SharedHubControl>>,
}

impl Drop for RemoteTopologyWatcherGuard {
    fn drop(&mut self) {
        let mut guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
        guard.watcher_count = guard.watcher_count.saturating_sub(1);
        guard.sync_task();
    }
}

impl ThinRemoteTopologyHub {
    pub(crate) fn new(
        redeemer: Redeemer,
        remotes: Remotes,
        runtime: tokio::runtime::Handle,
        timings: ThinRemoteTopologyTimings,
    ) -> Self {
        let (tx, _) = watch::channel(RemoteNetworkTopologySnapshot::default());
        Self {
            control: Arc::new(Mutex::new(SharedHubControl {
                watcher_count: 0,
                backgrounded: false,
                task: None,
                tx,
                live_refs: Arc::new(Mutex::new(LiveDetailRefStore::default())),
                reconcile_notify: Arc::new(Notify::new()),
                redeemer,
                remotes,
                runtime,
                timings,
            })),
        }
    }

    /// Acquires a foreground map watcher guard, starting shared subscriptions
    /// when this is the first active foreground watcher.
    pub(crate) fn acquire_watcher(&self) -> RemoteTopologyWatcherGuard {
        let mut guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
        guard.watcher_count = guard.watcher_count.saturating_add(1);
        guard.sync_task();
        RemoteTopologyWatcherGuard {
            control: Arc::clone(&self.control),
        }
    }

    /// Subscribes to aggregated remote topology snapshots.
    pub(crate) fn subscribe(&self) -> watch::Receiver<RemoteNetworkTopologySnapshot> {
        self.control
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tx
            .subscribe()
    }

    /// Current aggregated remote topology snapshot (empty when no foreground
    /// map is active or app is backgrounded).
    pub(crate) fn snapshot(&self) -> RemoteNetworkTopologySnapshot {
        self.control
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tx
            .borrow()
            .clone()
    }

    /// Returns whether a live temporary `detail_ref` is currently held for
    /// this disclosed remote connection.
    pub(crate) fn has_live_detail_ref(
        &self,
        reporter_fingerprint: &str,
        direction: DisclosedDirection,
        peer_fingerprint: &str,
        connection_id: &str,
    ) -> bool {
        let guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.should_run() {
            return false;
        }
        let store = guard.live_refs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(reporter) = store.by_reporter.get(reporter_fingerprint) else {
            return false;
        };
        if reporter.stale
            || !reporter.supports_details
            || reporter.coverage_state != ReporterCoverageState::Reporting
        {
            return false;
        }
        let key = (
            direction,
            peer_fingerprint.to_owned(),
            connection_id.to_owned(),
        );
        reporter.live_connections.contains(&key) && reporter.refs.contains_key(&key)
    }

    /// Notifies the hub that paired servers or connectivity changed so newly
    /// connected or removed servers are picked up immediately.
    pub(crate) fn notify_changed(&self) {
        let guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
        if guard.should_run() {
            guard.reconcile_notify.notify_one();
        }
    }

    /// Called when the app genuinely leaves the foreground: cancels all
    /// subscriptions and purges all remote topology, details, and references.
    pub(crate) fn set_backgrounded(&self, backgrounded: bool) {
        let mut guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
        if guard.backgrounded == backgrounded {
            return;
        }
        guard.backgrounded = backgrounded;
        guard.sync_task();
    }

    /// Called on genuine foreground return or system wake: purges any old
    /// remote state and requires fresh authorised snapshots if any foreground
    /// map watcher is still open.
    pub(crate) fn on_foreground_return(&self) {
        let mut guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
        guard.backgrounded = false;
        guard.stop_and_clear();
        guard.sync_task();
    }

    /// Reveals identifying network details on demand for one currently
    /// disclosed live remote connection strictly over an existing connection
    /// (`#1298`), rejecting late replies if revoked, superseded, stale,
    /// backgrounded, or after the last foreground map closes.
    pub(crate) async fn reveal_connection_details(
        &self,
        target_id: &str,
    ) -> (
        RemoteConnectionDetailStatus,
        Option<DisclosedConnectionDetail>,
        String,
    ) {
        let Some((reporter_fp, direction, peer_fp, connection_id)) =
            decode_detail_target_id(target_id)
        else {
            return (
                RemoteConnectionDetailStatus::ReferenceExpired,
                None,
                String::new(),
            );
        };

        let (redeemer, pin, reporter_name, take_outcome) = {
            let guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
            let held = guard.remotes.held();
            let matching = held
                .iter()
                .find(|stored| stored.remote.fingerprint == reporter_fp);
            let reporter_name = matching
                .map(|s| s.remote.name.clone())
                .unwrap_or_else(|| "server".to_owned());
            let pin = matching.map(|s| s.server_pin);
            let outcome = self.take_detail_ref_locked(
                &guard,
                &reporter_fp,
                direction,
                &peer_fp,
                &connection_id,
            );
            (guard.redeemer.clone(), pin, reporter_name, outcome)
        };

        let (expected_generation, detail_ref) = match take_outcome {
            TakeDetailRefOutcome::Ready {
                generation,
                detail_ref,
            } => (generation, detail_ref),
            TakeDetailRefOutcome::Status(status) => return (status, None, reporter_name),
        };

        let Some(pin) = pin else {
            return (
                RemoteConnectionDetailStatus::Unavailable,
                None,
                reporter_name,
            );
        };

        match redeemer
            .fetch_existing_network_topology_connection_details(pin, detail_ref)
            .await
        {
            ExistingTopologyDetailFetch::Detail(mut detail) => {
                let next_detail_ref = detail.next_detail_ref.take();
                if self.commit_detail_reply(
                    &reporter_fp,
                    direction,
                    &peer_fp,
                    &connection_id,
                    expected_generation,
                    next_detail_ref,
                ) {
                    (
                        RemoteConnectionDetailStatus::Loaded,
                        Some(*detail),
                        reporter_name,
                    )
                } else {
                    // Late reply rejected: revoked, superseded, stale,
                    // connection gone, backgrounded, or last map closed.
                    (
                        RemoteConnectionDetailStatus::ReferenceExpired,
                        None,
                        reporter_name,
                    )
                }
            }
            ExistingTopologyDetailFetch::ReferenceExpired => (
                RemoteConnectionDetailStatus::ReferenceExpired,
                None,
                reporter_name,
            ),
            ExistingTopologyDetailFetch::NoExistingConnection => (
                RemoteConnectionDetailStatus::NoExistingConnection,
                None,
                reporter_name,
            ),
            ExistingTopologyDetailFetch::AccessRestricted => (
                RemoteConnectionDetailStatus::AccessRestricted,
                None,
                reporter_name,
            ),
            ExistingTopologyDetailFetch::ReporterNeedsUpdate => (
                RemoteConnectionDetailStatus::ReporterNeedsUpdate,
                None,
                reporter_name,
            ),
            ExistingTopologyDetailFetch::LocalNeedsUpdate => (
                RemoteConnectionDetailStatus::LocalNeedsUpdate,
                None,
                reporter_name,
            ),
            ExistingTopologyDetailFetch::Unavailable => (
                RemoteConnectionDetailStatus::Unavailable,
                None,
                reporter_name,
            ),
        }
    }

    fn take_detail_ref_locked(
        &self,
        guard: &SharedHubControl,
        reporter_fp: &str,
        direction: DisclosedDirection,
        peer_fp: &str,
        connection_id: &str,
    ) -> TakeDetailRefOutcome {
        if !guard.should_run() {
            return TakeDetailRefOutcome::Status(RemoteConnectionDetailStatus::Unavailable);
        }
        let mut store = guard.live_refs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(reporter) = store.by_reporter.get_mut(reporter_fp) else {
            return TakeDetailRefOutcome::Status(RemoteConnectionDetailStatus::Unavailable);
        };
        match reporter.coverage_state {
            ReporterCoverageState::AccessRestricted => {
                return TakeDetailRefOutcome::Status(
                    RemoteConnectionDetailStatus::AccessRestricted,
                );
            }
            ReporterCoverageState::ReporterNeedsUpdate => {
                return TakeDetailRefOutcome::Status(
                    RemoteConnectionDetailStatus::ReporterNeedsUpdate,
                );
            }
            ReporterCoverageState::LocalNeedsUpdate => {
                return TakeDetailRefOutcome::Status(
                    RemoteConnectionDetailStatus::LocalNeedsUpdate,
                );
            }
            ReporterCoverageState::NoExistingConnection => {
                return TakeDetailRefOutcome::Status(
                    RemoteConnectionDetailStatus::NoExistingConnection,
                );
            }
            ReporterCoverageState::Stale => {
                return TakeDetailRefOutcome::Status(
                    RemoteConnectionDetailStatus::ReferenceExpired,
                );
            }
            ReporterCoverageState::Unavailable | ReporterCoverageState::Delayed => {
                return TakeDetailRefOutcome::Status(RemoteConnectionDetailStatus::Unavailable);
            }
            ReporterCoverageState::Reporting => {}
        }
        if !reporter.supports_details {
            return TakeDetailRefOutcome::Status(RemoteConnectionDetailStatus::ReporterNeedsUpdate);
        }
        if reporter.stale {
            return TakeDetailRefOutcome::Status(RemoteConnectionDetailStatus::ReferenceExpired);
        }
        let key = (direction, peer_fp.to_owned(), connection_id.to_owned());
        if !reporter.live_connections.contains(&key) {
            return TakeDetailRefOutcome::Status(RemoteConnectionDetailStatus::ReferenceExpired);
        }
        let Some(detail_ref) = reporter.refs.remove(&key) else {
            return TakeDetailRefOutcome::Status(RemoteConnectionDetailStatus::ReferenceExpired);
        };
        TakeDetailRefOutcome::Ready {
            generation: reporter.generation,
            detail_ref,
        }
    }

    fn commit_detail_reply(
        &self,
        reporter_fp: &str,
        direction: DisclosedDirection,
        peer_fp: &str,
        connection_id: &str,
        expected_generation: u64,
        next_detail_ref: Option<String>,
    ) -> bool {
        let guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.should_run() {
            return false;
        }
        let mut store = guard.live_refs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(reporter) = store.by_reporter.get_mut(reporter_fp) else {
            return false;
        };
        if reporter.generation != expected_generation
            || reporter.stale
            || reporter.coverage_state != ReporterCoverageState::Reporting
        {
            return false;
        }
        let key = (direction, peer_fp.to_owned(), connection_id.to_owned());
        if !reporter.live_connections.contains(&key) {
            return false;
        }
        if let Some(next_ref) = next_detail_ref {
            reporter.refs.insert(key, next_ref);
        }
        true
    }
}

#[derive(Clone, Debug)]
struct DistinctOutgoingServer {
    fingerprint: String,
    pin: Fingerprint,
    name: String,
    has_live_connection: bool,
    static_block: Option<ReporterCoverageState>,
}

fn distinct_outgoing_servers(
    remotes: &Remotes,
    redeemer: &Redeemer,
) -> Vec<DistinctOutgoingServer> {
    let live_fps: HashSet<String> = redeemer
        .live_outgoing_connections()
        .into_iter()
        .map(|rec| rec.peer_fingerprint)
        .collect();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<DistinctOutgoingServer> = Vec::new();
    for stored in remotes.held() {
        let fp = stored.remote.fingerprint.clone();
        let has_live = live_fps.contains(&fp);
        let static_block = if stored
            .remote
            .grant()
            .is_some_and(|g| g.capabilities().is_empty())
        {
            Some(ReporterCoverageState::AccessRestricted)
        } else {
            None
        };
        if let Some(&idx) = seen.get(&fp) {
            out[idx].has_live_connection |= has_live;
            if out[idx].static_block.is_some() && static_block.is_none() {
                out[idx].static_block = None;
            }
            continue;
        }
        seen.insert(fp.clone(), out.len());
        out.push(DistinctOutgoingServer {
            fingerprint: fp,
            pin: stored.server_pin,
            name: stored.remote.name,
            has_live_connection: has_live,
            static_block,
        });
    }
    out
}

#[derive(Clone, Debug)]
struct ActiveReport {
    generation: u64,
    snapshot: NetworkTopologySnapshot,
    stale: bool,
    delayed: bool,
    history_gap: bool,
    last_progress_at: Instant,
    supports_heartbeats: bool,
}

struct ActiveWorker {
    generation: u64,
    handle: JoinHandle<()>,
    carrier_connection_id: Option<String>,
    supports_heartbeats: bool,
    supports_details: bool,
}

enum WorkerMessage {
    Bound {
        reporter_fingerprint: String,
        generation: u64,
        connection_id: String,
        supports_heartbeats: bool,
        supports_details: bool,
    },
    Snapshot {
        reporter_fingerprint: String,
        generation: u64,
        event: NetworkTopologyEvent,
    },
    Heartbeat {
        reporter_fingerprint: String,
        generation: u64,
        delayed: bool,
        detail_refs: Vec<DisclosedConnectionRef>,
    },
    GapDetected {
        reporter_fingerprint: String,
        generation: u64,
    },
    Withdrawn {
        reporter_fingerprint: String,
        generation: u64,
        reason: NetworkTopologyWithdrawalReason,
    },
    StreamEnded {
        reporter_fingerprint: String,
        generation: u64,
    },
    Failed {
        reporter_fingerprint: String,
        generation: u64,
        state: ReporterCoverageState,
    },
}

struct HubRunner {
    redeemer: Redeemer,
    remotes: Remotes,
    tx: watch::Sender<RemoteNetworkTopologySnapshot>,
    live_refs: Arc<Mutex<LiveDetailRefStore>>,
    worker_tx: mpsc::UnboundedSender<WorkerMessage>,
    timings: ThinRemoteTopologyTimings,
    next_generation: u64,
    revision: u64,
    workers: HashMap<String, ActiveWorker>,
    reports: HashMap<String, ActiveReport>,
    worker_states: HashMap<String, ReporterCoverageState>,
    servers: Vec<DistinctOutgoingServer>,
}

impl Drop for HubRunner {
    fn drop(&mut self) {
        for (_, worker) in self.workers.drain() {
            worker.handle.abort();
        }
        self.live_refs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .by_reporter
            .clear();
    }
}

impl HubRunner {
    fn alloc_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.saturating_add(1);
        self.next_generation
    }

    fn sync_servers(&mut self) {
        self.servers = distinct_outgoing_servers(&self.remotes, &self.redeemer);
        let live_fps: HashSet<String> =
            self.servers.iter().map(|s| s.fingerprint.clone()).collect();

        // Remove workers, reports, and detail refs for unpaired servers.
        let removed_workers: Vec<String> = self
            .workers
            .keys()
            .filter(|fp| !live_fps.contains(*fp))
            .cloned()
            .collect();
        for fp in removed_workers {
            if let Some(worker) = self.workers.remove(&fp) {
                worker.handle.abort();
            }
            self.reports.remove(&fp);
            self.worker_states.remove(&fp);
            self.live_refs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .by_reporter
                .remove(&fp);
        }

        let mut stagger_index = 0u32;
        for server in self.servers.clone() {
            let fp = server.fingerprint.clone();
            if let Some(block_state) = server.static_block {
                if let Some(worker) = self.workers.remove(&fp) {
                    worker.handle.abort();
                }
                self.reports.remove(&fp);
                self.worker_states.insert(fp.clone(), block_state);
                self.set_reporter_ref_state(&fp, 0, false, false, block_state);
                continue;
            }

            if !server.has_live_connection {
                if let Some(worker) = self.workers.remove(&fp) {
                    worker.handle.abort();
                }
                let stale_gen = if let Some(report) = self.reports.get_mut(&fp) {
                    mark_report_stale(report);
                    Some(report.generation)
                } else {
                    None
                };
                if let Some(stale_gen) = stale_gen {
                    self.set_reporter_ref_state(
                        &fp,
                        stale_gen,
                        false,
                        true,
                        ReporterCoverageState::Stale,
                    );
                } else {
                    self.worker_states
                        .insert(fp.clone(), ReporterCoverageState::NoExistingConnection);
                    self.set_reporter_ref_state(
                        &fp,
                        0,
                        false,
                        false,
                        ReporterCoverageState::NoExistingConnection,
                    );
                }
                continue;
            }

            // Server has an existing open connection and is not statically
            // blocked. Ensure exactly one worker subscription is active.
            if self.workers.contains_key(&fp) {
                continue;
            }
            // Don't spin-loop against confirmed AccessRestricted or
            // ReporterNeedsUpdate / LocalNeedsUpdate until pairings change.
            if matches!(
                self.worker_states.get(&fp),
                Some(
                    ReporterCoverageState::AccessRestricted
                        | ReporterCoverageState::ReporterNeedsUpdate
                        | ReporterCoverageState::LocalNeedsUpdate
                )
            ) {
                continue;
            }

            let delay = self
                .timings
                .stagger_step
                .saturating_mul(stagger_index)
                .min(self.timings.max_stagger_delay);
            stagger_index = stagger_index.saturating_add(1);
            self.spawn_worker(&server, delay);
        }

        self.publish();
    }

    fn spawn_worker(&mut self, server: &DistinctOutgoingServer, stagger_delay: Duration) {
        let generation = self.alloc_generation();
        let fp = server.fingerprint.clone();
        let worker_fp = fp.clone();
        let pin = server.pin;
        let redeemer = self.redeemer.clone();
        let tx = self.worker_tx.clone();
        if !self.reports.contains_key(&fp) && !stagger_delay.is_zero() {
            self.worker_states
                .insert(fp.clone(), ReporterCoverageState::Delayed);
        }
        let handle = tokio::spawn(async move {
            let fp = worker_fp;
            if !stagger_delay.is_zero() {
                tokio::time::sleep(stagger_delay).await;
            }
            match redeemer.open_existing_network_topology_events(pin).await {
                ExistingTopologyStreamOpen::Stream(mut stream) => {
                    let supports_heartbeats = stream
                        .reporter_protocol_version()
                        .is_none_or(|v| v >= NETWORK_TOPOLOGY_LIVE_CONNECTIONS_SINCE);
                    let supports_details = stream
                        .reporter_protocol_version()
                        .is_none_or(|v| v >= NETWORK_TOPOLOGY_DETAILS_SINCE);
                    let _ = tx.send(WorkerMessage::Bound {
                        reporter_fingerprint: fp.clone(),
                        generation,
                        connection_id: stream.connection_id().to_owned(),
                        supports_heartbeats,
                        supports_details,
                    });
                    let mut last_seq = 0u64;
                    let mut saw_initial = false;
                    while let Some(item) = stream.next_item().await {
                        match item {
                            NetworkTopologyStreamItem::Snapshot { event, .. } => {
                                if event.snapshot.reporter_fingerprint != fp {
                                    continue;
                                }
                                if saw_initial && event.seq <= last_seq {
                                    continue;
                                }
                                saw_initial = true;
                                last_seq = event.seq;
                                if tx
                                    .send(WorkerMessage::Snapshot {
                                        reporter_fingerprint: fp.clone(),
                                        generation,
                                        event,
                                    })
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            NetworkTopologyStreamItem::Changed { event, .. } => {
                                if event.snapshot.reporter_fingerprint != fp {
                                    continue;
                                }
                                if event.seq <= last_seq {
                                    continue;
                                }
                                if last_seq > 0 && event.seq != last_seq.saturating_add(1) {
                                    let _ = tx.send(WorkerMessage::GapDetected {
                                        reporter_fingerprint: fp,
                                        generation,
                                    });
                                    return;
                                }
                                saw_initial = true;
                                last_seq = event.seq;
                                if tx
                                    .send(WorkerMessage::Snapshot {
                                        reporter_fingerprint: fp.clone(),
                                        generation,
                                        event,
                                    })
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            NetworkTopologyStreamItem::Heartbeat { heartbeat, .. } => {
                                if heartbeat.seq < last_seq {
                                    continue;
                                }
                                if last_seq > 0 && heartbeat.seq > last_seq {
                                    let _ = tx.send(WorkerMessage::GapDetected {
                                        reporter_fingerprint: fp,
                                        generation,
                                    });
                                    return;
                                }
                                if tx
                                    .send(WorkerMessage::Heartbeat {
                                        reporter_fingerprint: fp.clone(),
                                        generation,
                                        delayed: heartbeat.delayed,
                                        detail_refs: heartbeat.detail_refs,
                                    })
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            NetworkTopologyStreamItem::Withdrawn(withdrawn) => {
                                let _ = tx.send(WorkerMessage::Withdrawn {
                                    reporter_fingerprint: fp,
                                    generation,
                                    reason: withdrawn.reason,
                                });
                                return;
                            }
                        }
                    }
                    drop(stream);
                    let _ = tx.send(WorkerMessage::StreamEnded {
                        reporter_fingerprint: fp.clone(),
                        generation,
                    });
                    let ended_state = match redeemer.fetch_existing_network_topology(pin).await {
                        ExistingTopologyFetch::AccessRestricted => {
                            ReporterCoverageState::AccessRestricted
                        }
                        ExistingTopologyFetch::ReporterNeedsUpdate => {
                            ReporterCoverageState::ReporterNeedsUpdate
                        }
                        ExistingTopologyFetch::LocalNeedsUpdate => {
                            ReporterCoverageState::LocalNeedsUpdate
                        }
                        ExistingTopologyFetch::NoExistingConnection => {
                            ReporterCoverageState::NoExistingConnection
                        }
                        ExistingTopologyFetch::Snapshot(_) | ExistingTopologyFetch::Unavailable => {
                            ReporterCoverageState::Unavailable
                        }
                    };
                    let _ = tx.send(WorkerMessage::Failed {
                        reporter_fingerprint: fp,
                        generation,
                        state: ended_state,
                    });
                }
                ExistingTopologyStreamOpen::NoExistingConnection => {
                    let _ = tx.send(WorkerMessage::Failed {
                        reporter_fingerprint: fp,
                        generation,
                        state: ReporterCoverageState::NoExistingConnection,
                    });
                }
                ExistingTopologyStreamOpen::AccessRestricted => {
                    let _ = tx.send(WorkerMessage::Failed {
                        reporter_fingerprint: fp,
                        generation,
                        state: ReporterCoverageState::AccessRestricted,
                    });
                }
                ExistingTopologyStreamOpen::ReporterNeedsUpdate => {
                    let _ = tx.send(WorkerMessage::Failed {
                        reporter_fingerprint: fp,
                        generation,
                        state: ReporterCoverageState::ReporterNeedsUpdate,
                    });
                }
                ExistingTopologyStreamOpen::LocalNeedsUpdate => {
                    let _ = tx.send(WorkerMessage::Failed {
                        reporter_fingerprint: fp,
                        generation,
                        state: ReporterCoverageState::LocalNeedsUpdate,
                    });
                }
                ExistingTopologyStreamOpen::Unavailable => {
                    let _ = tx.send(WorkerMessage::Failed {
                        reporter_fingerprint: fp,
                        generation,
                        state: ReporterCoverageState::Unavailable,
                    });
                }
            }
        });
        self.workers.insert(
            fp,
            ActiveWorker {
                generation,
                handle,
                carrier_connection_id: None,
                supports_heartbeats: true,
                supports_details: false,
            },
        );
    }

    fn handle_worker_message(&mut self, msg: WorkerMessage) {
        match msg {
            WorkerMessage::Bound {
                reporter_fingerprint,
                generation,
                connection_id,
                supports_heartbeats,
                supports_details,
            } => {
                if let Some(worker) = self.workers.get_mut(&reporter_fingerprint)
                    && worker.generation == generation
                {
                    worker.carrier_connection_id = Some(connection_id);
                    worker.supports_heartbeats = supports_heartbeats;
                    worker.supports_details = supports_details;
                }
            }
            WorkerMessage::Snapshot {
                reporter_fingerprint,
                generation,
                event,
            } => {
                let Some(worker) = self.workers.get(&reporter_fingerprint) else {
                    return;
                };
                if worker.generation != generation {
                    // Reject late / superseded snapshot.
                    return;
                }
                let supports_heartbeats = worker.supports_heartbeats;
                let supports_details = worker.supports_details;
                let prev_gap = self
                    .reports
                    .get(&reporter_fingerprint)
                    .is_some_and(|r| r.stale || r.history_gap);
                let mut sanitized = event.snapshot;
                let mut live_connections = HashSet::new();
                let mut refs = HashMap::new();
                for rel in &mut sanitized.relationships {
                    for conn in &mut rel.connections {
                        let key = (
                            rel.direction,
                            rel.peer_fingerprint.clone(),
                            conn.connection_id.clone(),
                        );
                        live_connections.insert(key.clone());
                        if let Some(token) = conn.detail_ref.take() {
                            refs.insert(key, token);
                        }
                    }
                }
                {
                    let mut store = self.live_refs.lock().unwrap_or_else(|e| e.into_inner());
                    store.by_reporter.insert(
                        reporter_fingerprint.clone(),
                        ReporterDetailRefState {
                            generation,
                            supports_details,
                            stale: false,
                            coverage_state: ReporterCoverageState::Reporting,
                            live_connections,
                            refs,
                        },
                    );
                }
                self.reports.insert(
                    reporter_fingerprint.clone(),
                    ActiveReport {
                        generation,
                        snapshot: sanitized,
                        stale: false,
                        delayed: event.delayed,
                        history_gap: prev_gap,
                        last_progress_at: Instant::now(),
                        supports_heartbeats,
                    },
                );
                self.worker_states
                    .insert(reporter_fingerprint, ReporterCoverageState::Reporting);
                self.publish();
            }
            WorkerMessage::Heartbeat {
                reporter_fingerprint,
                generation,
                delayed,
                detail_refs,
            } => {
                let Some(worker) = self.workers.get(&reporter_fingerprint) else {
                    return;
                };
                if worker.generation != generation {
                    return;
                }
                if let Some(report) = self.reports.get_mut(&reporter_fingerprint)
                    && report.generation == generation
                    && !report.stale
                {
                    report.last_progress_at = Instant::now();
                    report.delayed = delayed;
                }
                if !detail_refs.is_empty() {
                    let mut store = self.live_refs.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(entry) = store.by_reporter.get_mut(&reporter_fingerprint)
                        && entry.generation == generation
                        && !entry.stale
                    {
                        for item in detail_refs {
                            let key = (item.direction, item.peer_fingerprint, item.connection_id);
                            if entry.live_connections.contains(&key) {
                                entry.refs.insert(key, item.detail_ref);
                            }
                        }
                    }
                }
                self.publish();
            }
            WorkerMessage::GapDetected {
                reporter_fingerprint,
                generation,
            } => {
                if self
                    .workers
                    .get(&reporter_fingerprint)
                    .is_some_and(|w| w.generation == generation)
                {
                    self.workers.remove(&reporter_fingerprint);
                } else {
                    return;
                }
                if let Some(report) = self.reports.get_mut(&reporter_fingerprint) {
                    mark_report_stale(report);
                    report.history_gap = true;
                }
                self.set_reporter_ref_state(
                    &reporter_fingerprint,
                    generation,
                    false,
                    true,
                    ReporterCoverageState::Stale,
                );
                self.worker_states
                    .insert(reporter_fingerprint, ReporterCoverageState::Stale);
                self.publish();
                self.sync_servers();
            }
            WorkerMessage::Withdrawn {
                reporter_fingerprint,
                generation,
                reason,
            } => {
                if self
                    .workers
                    .get(&reporter_fingerprint)
                    .is_some_and(|w| w.generation == generation)
                {
                    self.workers.remove(&reporter_fingerprint);
                } else {
                    return;
                }
                // Known loss of read access: immediately purge this reporter's
                // entire contribution and invalidate all detail refs.
                self.reports.remove(&reporter_fingerprint);
                let state = match reason {
                    NetworkTopologyWithdrawalReason::AccessRevoked => {
                        ReporterCoverageState::AccessRestricted
                    }
                    NetworkTopologyWithdrawalReason::Unknown => ReporterCoverageState::Unavailable,
                };
                self.worker_states
                    .insert(reporter_fingerprint.clone(), state);
                self.set_reporter_ref_state(&reporter_fingerprint, generation, false, false, state);
                self.publish();
            }
            WorkerMessage::StreamEnded {
                reporter_fingerprint,
                generation,
            } => {
                if self
                    .workers
                    .get(&reporter_fingerprint)
                    .is_none_or(|w| w.generation != generation)
                {
                    return;
                }
                if let Some(report) = self.reports.get_mut(&reporter_fingerprint) {
                    mark_report_stale(report);
                }
                self.set_reporter_ref_state(
                    &reporter_fingerprint,
                    generation,
                    false,
                    true,
                    ReporterCoverageState::Stale,
                );
                self.publish();
            }
            WorkerMessage::Failed {
                reporter_fingerprint,
                generation,
                state,
            } => {
                if self
                    .workers
                    .get(&reporter_fingerprint)
                    .is_some_and(|w| w.generation == generation)
                {
                    self.workers.remove(&reporter_fingerprint);
                } else {
                    return;
                }
                if matches!(
                    state,
                    ReporterCoverageState::AccessRestricted
                        | ReporterCoverageState::ReporterNeedsUpdate
                        | ReporterCoverageState::LocalNeedsUpdate
                ) {
                    self.reports.remove(&reporter_fingerprint);
                } else if let Some(report) = self.reports.get_mut(&reporter_fingerprint) {
                    mark_report_stale(report);
                }
                self.worker_states
                    .insert(reporter_fingerprint.clone(), state);
                self.set_reporter_ref_state(&reporter_fingerprint, generation, false, true, state);
                self.publish();
            }
        }
    }

    fn check_staleness_and_expiry(&mut self) {
        let now = Instant::now();
        let mut changed = false;
        let mut expired = Vec::new();
        for (fp, report) in &mut self.reports {
            let elapsed = now.saturating_duration_since(report.last_progress_at);
            if elapsed >= self.timings.expire_after {
                expired.push(fp.clone());
                changed = true;
            } else if !report.stale
                && report.supports_heartbeats
                && elapsed >= self.timings.stale_after
            {
                mark_report_stale(report);
                self.worker_states
                    .insert(fp.clone(), ReporterCoverageState::Stale);
                let mut store = self.live_refs.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(entry) = store.by_reporter.get_mut(fp) {
                    entry.stale = true;
                    entry.coverage_state = ReporterCoverageState::Stale;
                    entry.live_connections.clear();
                    entry.refs.clear();
                }
                changed = true;
            }
        }
        for fp in expired {
            self.reports.remove(&fp);
            self.live_refs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .by_reporter
                .remove(&fp);
            if self.worker_states.get(&fp) == Some(&ReporterCoverageState::Stale) {
                self.worker_states
                    .insert(fp, ReporterCoverageState::Unavailable);
            }
        }
        if changed {
            self.publish();
        }
    }

    fn set_reporter_ref_state(
        &self,
        fp: &str,
        generation: u64,
        supports_details: bool,
        stale: bool,
        coverage_state: ReporterCoverageState,
    ) {
        let mut store = self.live_refs.lock().unwrap_or_else(|e| e.into_inner());
        store.by_reporter.insert(
            fp.to_owned(),
            ReporterDetailRefState {
                generation,
                supports_details,
                stale,
                coverage_state,
                live_connections: HashSet::new(),
                refs: HashMap::new(),
            },
        );
    }

    fn publish(&mut self) {
        let now = Instant::now();
        let mut coverage = Vec::with_capacity(self.servers.len());
        let mut reports = Vec::new();
        for server in &self.servers {
            let fp = &server.fingerprint;
            if let Some(report) = self.reports.get(fp) {
                let age_ms = now
                    .saturating_duration_since(report.last_progress_at)
                    .as_millis() as u64;
                let (state, expires_in_ms) = if report.stale {
                    let rem = self
                        .timings
                        .expire_after
                        .saturating_sub(now.saturating_duration_since(report.last_progress_at))
                        .as_millis() as u64;
                    (ReporterCoverageState::Stale, Some(rem))
                } else {
                    (ReporterCoverageState::Reporting, None)
                };
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: fp.clone(),
                    reporter_name: server.name.clone(),
                    state,
                    disclosed_relationship_count: report.snapshot.relationships.len() as u32,
                    stale: report.stale,
                    delayed: report.delayed,
                    last_progress_age_ms: Some(age_ms),
                    expires_in_ms,
                });
                reports.push(RemoteTopologyReport {
                    reporter_fingerprint: fp.clone(),
                    reporter_name: server.name.clone(),
                    stale: report.stale,
                    delayed: report.delayed,
                    last_progress_age_ms: Some(age_ms),
                    relationships: report.snapshot.relationships.clone(),
                    history_gap: report.history_gap,
                });
            } else {
                let fallback = if let Some(block) = server.static_block {
                    block
                } else if server.has_live_connection {
                    ReporterCoverageState::Delayed
                } else {
                    ReporterCoverageState::NoExistingConnection
                };
                let state = self.worker_states.get(fp).copied().unwrap_or(fallback);
                coverage.push(ReporterCoverage {
                    reporter_fingerprint: fp.clone(),
                    reporter_name: server.name.clone(),
                    state,
                    disclosed_relationship_count: 0,
                    stale: state == ReporterCoverageState::Stale,
                    delayed: state == ReporterCoverageState::Delayed,
                    last_progress_age_ms: None,
                    expires_in_ms: None,
                });
            }
        }
        self.revision = self.revision.saturating_add(1);
        let _ = self.tx.send(RemoteNetworkTopologySnapshot {
            server_epoch: 0,
            revision: self.revision,
            coverage,
            reports,
        });
    }
}

fn mark_report_stale(report: &mut ActiveReport) {
    report.stale = true;
    // Withdraw live connection claims when a report goes stale; keep
    // relationships attributed as stale until expiry (`#1250`, `#1296`).
    for rel in &mut report.snapshot.relationships {
        rel.connections.clear();
    }
}

async fn run_thin_topology_hub(
    redeemer: Redeemer,
    remotes: Remotes,
    reconcile_notify: Arc<Notify>,
    tx: watch::Sender<RemoteNetworkTopologySnapshot>,
    live_refs: Arc<Mutex<LiveDetailRefStore>>,
    timings: ThinRemoteTopologyTimings,
) {
    let (worker_tx, mut worker_rx) = mpsc::unbounded_channel();
    let mut runner = HubRunner {
        redeemer,
        remotes,
        tx,
        live_refs,
        worker_tx,
        timings,
        next_generation: 0,
        revision: 0,
        workers: HashMap::new(),
        reports: HashMap::new(),
        worker_states: HashMap::new(),
        servers: Vec::new(),
    };
    runner.sync_servers();

    let tick_period = (timings.stale_after / 4)
        .max(Duration::from_millis(25))
        .min(Duration::from_secs(5));
    let mut tick = tokio::time::interval(tick_period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = reconcile_notify.notified() => {
                runner.sync_servers();
            }
            Some(msg) = worker_rx.recv() => {
                runner.handle_worker_message(msg);
            }
            _ = tick.tick() => {
                runner.check_staleness_and_expiry();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detail_target_id_round_trips_without_raw_tokens() {
        let encoded =
            encode_detail_target_id("fp-studio", DisclosedDirection::Outgoing, "fp-nas", "c1");
        assert!(!encoded.contains("secret"));
        let decoded = decode_detail_target_id(&encoded).expect("decodes");
        assert_eq!(
            decoded,
            (
                "fp-studio".to_owned(),
                DisclosedDirection::Outgoing,
                "fp-nas".to_owned(),
                "c1".to_owned()
            )
        );
        assert!(decode_detail_target_id("invalid").is_none());
    }
}
