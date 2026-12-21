//! Server-side QUIC multipath coordinator (#1186, Spec #1168).
//!
//! Responsibilities:
//! - Reject any attempt to open paths from the server (only the QUIC client opens paths).
//! - Validate incoming client-opened paths (`PathEvent::Established`), classify their
//!   [`RouteOwner`] / relay generation, and enforce [`RoutePolicy`] immediately.
//! - Announce validated status (`PATH_STATUS_BACKUP` / `PATH_STATUS_AVAILABLE`) so the
//!   client has authenticated proof of server-side validation before promoting a path.
//! - Mirror client scheduling transitions (`PathEvent::RemoteStatus`) onto the server
//!   scheduler once a path is locally validated and permitted.
//! - Detect silent one-way or two-way failure on the server's active path independently
//!   of application output (without false triggers on ACK-only packets) and fail over to
//!   a validated permitted survivor.
//! - Apply policy cuts (`DisableDirect`, `DisableRelay`, `RevokeRelayAssociation`,
//!   `SupersedeRelayGeneration`, `PeerRemoved`, `ServingShutdown`) immediately.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::SocketAddr,
    sync::{Arc, RwLock},
    time::Instant,
};

use futures_util::StreamExt;
use noq::{Connection, FourTuple, MultipathCapacity, PathEvent, PathId, PathStatus};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::multipath::{
    config::MultipathConfig,
    model::{
        FreshRecoveryNeed, FreshRecoveryReason, MultipathError, MultipathEvent, MultipathSnapshot,
        ObservedMultipathPaths, PathRole, PolicyCut, PolicyCutOutcome, PromotionReason,
        RetireReason, RouteDescriptor, RouteId, RouteOwner, RoutePolicy, RoutePreference,
    },
    shared::{PathLiveness, RouteMeta, build_multipath_snapshot, observe_credit_replenished},
};

/// Thread-safe mapping from incoming remote/tuple addresses to [`RouteOwner`] on the server,
/// enabling policy enforcement and distinct relay generation tracking per path.
#[derive(Clone, Debug)]
pub struct ServerRouteRegistry {
    inner: Arc<RwLock<RegistryInner>>,
}

type Classifier = Arc<dyn Fn(FourTuple) -> Option<RouteOwner> + Send + Sync>;

impl std::fmt::Debug for RegistryInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RegistryInner")
    }
}
struct RegistryInner {
    classifier: Option<Classifier>,
    by_remote: HashMap<SocketAddr, RouteOwner>,
    default_owner: Option<RouteOwner>,
}

impl Default for ServerRouteRegistry {
    fn default() -> Self {
        Self::new(Some(RouteOwner::Direct))
    }
}

impl ServerRouteRegistry {
    /// Creates a registry with an optional fallback owner for unclassified remote addresses.
    pub fn new(default_owner: Option<RouteOwner>) -> Self {
        Self {
            inner: Arc::new(RwLock::new(RegistryInner {
                by_remote: HashMap::new(),
                classifier: None,
                default_owner,
            })),
        }
    }

    /// Associates an incoming remote address with a [`RouteOwner`] (including distinct
    /// relay generations).
    pub fn register_remote(&self, remote: SocketAddr, owner: RouteOwner) {
        self.inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_remote
            .insert(remote, owner);
    }

    /// Removes an explicit remote address classification.
    pub fn unregister_remote(&self, remote: SocketAddr) {
        self.inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_remote
            .remove(&remote);
    }

    pub(crate) fn set_classifier(
        &self,
        f: impl Fn(FourTuple) -> Option<RouteOwner> + Send + Sync + 'static,
    ) {
        self.inner.write().unwrap().classifier = Some(Arc::new(f));
    }

    /// Classifies an incoming [`FourTuple`] into its [`RouteOwner`].
    pub fn classify(&self, tuple: FourTuple) -> Option<RouteOwner> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(classifier) = &guard.classifier {
            return classifier(tuple);
        }
        guard
            .by_remote
            .get(&tuple.remote())
            .copied()
            .or(guard.default_owner)
    }
}

enum ServerCommand {
    RelayFallback(crate::packet::RelayFallback),
    ApplyPolicyCut {
        cut: PolicyCut,
        reply: oneshot::Sender<Result<PolicyCutOutcome, MultipathError>>,
    },
    Snapshot {
        reply: oneshot::Sender<MultipathSnapshot>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

/// Cloneable control handle for [`ServerMultipathDriver`].
#[derive(Clone)]
pub struct ServerMultipathHandle {
    pub(crate) probes: Option<Arc<crate::packet::traversal::Responder>>,
    primary: tokio::sync::watch::Receiver<RouteOwner>,
    primary_route: tokio::sync::watch::Receiver<(RouteId, RouteOwner)>,
    observed_paths: tokio::sync::watch::Receiver<ObservedMultipathPaths>,
    route_paths: tokio::sync::watch::Receiver<HashMap<u64, PathId>>,
    conn: Connection,
    cmd_tx: mpsc::Sender<ServerCommand>,
    event_tx: broadcast::Sender<MultipathEvent>,
}

impl ServerMultipathHandle {
    pub(crate) fn relay_fallback(&self, fallback: crate::packet::RelayFallback) {
        // Never block control replies. QUIC's own loss recovery remains armed.
        let _ = self.cmd_tx.try_send(ServerCommand::RelayFallback(fallback));
    }

    /// Passive performance metrics for one route (or `PathId::ZERO` when
    /// `route_id` is `None`), without initiating probes or wakeups (`#1252`,
    /// `#1282`).
    pub fn path_performance(
        &self,
        route_id: Option<u64>,
    ) -> Option<shaman_pairing::CustomPathPerformance> {
        let path_id = match route_id {
            Some(rid) => *self.route_paths.borrow().get(&rid)?,
            None => PathId::ZERO,
        };
        let stats = self.conn.path_stats(path_id)?;
        Some(shaman_pairing::CustomPathPerformance {
            smoothed_rtt: stats.smoothed_rtt.zip(stats.rtt_sample_at),
            loss_window: Some((
                stats.eligible_sent_packets_30s,
                stats.eligible_lost_packets_30s,
            )),
            traffic_counters: Some(shaman_protocol::TransportByteCounters {
                bytes_sent: stats.udp_tx.bytes,
                bytes_received: stats.udp_rx.bytes,
                sampled_at_ms: 0,
            }),
        })
    }

    /// Returns the actual live remote `SocketAddr` for `route_id` (or
    /// `PathId::ZERO` when `None`), filtering out unspecified addresses and
    /// synthetic loopback relay mux addresses (`#1288`).
    pub fn path_remote_address(
        &self,
        route_id: Option<u64>,
        is_relay: bool,
    ) -> Option<std::net::SocketAddr> {
        let path_id = match route_id {
            Some(rid) => *self.route_paths.borrow().get(&rid)?,
            None => PathId::ZERO,
        };
        let remote = self.conn.path_remote_address(path_id)?;
        crate::filter_observed_socket_ip(remote.ip(), is_relay)?;
        Some(remote)
    }

    /// Returns the actual live local `IpAddr` for `route_id` (or
    /// `PathId::ZERO` when `None`) using stock `noq::Path::local_ip()`,
    /// filtering out unspecified addresses and synthetic loopback relay mux
    /// addresses (`#1289`).
    pub fn path_local_ip(&self, route_id: Option<u64>, is_relay: bool) -> Option<std::net::IpAddr> {
        let path_id = match route_id {
            Some(rid) => *self.route_paths.borrow().get(&rid)?,
            None => PathId::ZERO,
        };
        let local_ip = self.conn.path(path_id)?.local_ip().ok().flatten()?;
        crate::filter_observed_socket_ip(local_ip, is_relay)
    }

    /// Resets displayable RTT sample state and the rolling 30 s sending loss
    /// window for one route (or `PathId::ZERO` when `route_id` is `None`),
    /// e.g. on relay carrier change (`#1252`, `#1282`).
    pub fn reset_path_measurements(&self, route_id: Option<u64>) {
        let path_id = match route_id {
            Some(rid) => match self.route_paths.borrow().get(&rid).copied() {
                Some(pid) => pid,
                None => return,
            },
            None => PathId::ZERO,
        };
        self.conn.reset_path_measurements(path_id);
    }

    /// Resets displayable RTT sample state and rolling 30 s sending loss
    /// windows across all active paths on wake or roam (`#1252`, `#1282`).
    pub fn reset_all_path_measurements(&self) {
        self.conn.reset_all_path_measurements();
    }
    /// Last scheduler choice, independent of route offers and handshakes.
    pub fn primary(&self) -> tokio::sync::watch::Receiver<RouteOwner> {
        self.primary.clone()
    }

    /// Last scheduler choice with its distinct path-instance [`RouteId`],
    /// allowing observers to distinguish moves between paths of the same kind.
    pub fn primary_route(&self) -> tokio::sync::watch::Receiver<(RouteId, RouteOwner)> {
        self.primary_route.clone()
    }

    /// Atomic watch over this incoming connection's primary path and currently
    /// validated, permitted, ready standby backups (`#1279`).
    pub fn observed_paths(&self) -> tokio::sync::watch::Receiver<ObservedMultipathPaths> {
        self.observed_paths.clone()
    }

    /// Explicitly rejects server-side path opening: only the QUIC client opens paths
    /// (Spec #1168 shipping condition 4, #1186).
    pub fn open_path(&self, _route: RouteDescriptor) -> Result<RouteId, MultipathError> {
        Err(MultipathError::ServerCannotOpenPath)
    }

    /// Applies a [`PolicyCut`] immediately on the server connection.
    pub async fn apply_policy_cut(
        &self,
        cut: PolicyCut,
    ) -> Result<PolicyCutOutcome, MultipathError> {
        if matches!(
            cut,
            PolicyCut::DisableDirect
                | PolicyCut::DisablePunchedDirect
                | PolicyCut::PeerRemoved
                | PolicyCut::ServingShutdown
        ) {
            if let Some(slot) = &self.probes {
                slot.close();
            }
        } else if let Some(owner) = self.probe_owner() {
            owner.lock().unwrap().cancel();
        }
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ServerCommand::ApplyPolicyCut { cut, reply: tx })
            .await
            .map_err(|_| MultipathError::CoordinatorStopped)?;
        rx.await.map_err(|_| MultipathError::CoordinatorStopped)?
    }

    /// Returns a point-in-time snapshot of all server-tracked paths and capacity.
    pub async fn snapshot(&self) -> Result<MultipathSnapshot, MultipathError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ServerCommand::Snapshot { reply: tx })
            .await
            .map_err(|_| MultipathError::CoordinatorStopped)?;
        rx.await.map_err(|_| MultipathError::CoordinatorStopped)
    }

    /// Subscribes to bounded server multipath lifecycle events.
    pub fn subscribe_events(&self) -> broadcast::Receiver<MultipathEvent> {
        self.event_tx.subscribe()
    }

    /// Stops the server coordinator task cleanly without closing the underlying connection.
    pub async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(ServerCommand::Shutdown { reply: tx })
            .await
            .is_ok()
        {
            let _ = rx.await;
        }
    }
}

/// Bounded map buffering `PathEvent::RemoteStatus` frames that arrive before the matching
/// path completes `PathEvent::Established`.
#[derive(Debug)]
struct BoundedPendingRemoteStatus {
    entries: BTreeMap<PathId, PathStatus>,
    max_entries: usize,
}

impl BoundedPendingRemoteStatus {
    fn new(max_entries: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            max_entries: max_entries.max(1),
        }
    }

    fn insert(&mut self, id: PathId, status: PathStatus) {
        self.entries.insert(id, status);
        while self.entries.len() > self.max_entries {
            self.entries.pop_first();
        }
    }

    fn remove(&mut self, id: &PathId) -> Option<PathStatus> {
        self.entries.remove(id)
    }

    /// Evicts entries for path IDs already abandoned on `conn`.
    fn prune_abandoned(&mut self, conn: &Connection) {
        self.entries
            .retain(|id, _| conn.path_progress(*id).is_none_or(|p| !p.abandoned));
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Bounded driver task coordinating the server's QUIC multipath scheduler.
pub struct ServerMultipathDriver {
    primary: tokio::sync::watch::Sender<RouteOwner>,
    primary_route: tokio::sync::watch::Sender<(RouteId, RouteOwner)>,
    observed_paths: tokio::sync::watch::Sender<ObservedMultipathPaths>,
    route_paths: tokio::sync::watch::Sender<HashMap<u64, PathId>>,
    conn: Connection,
    pub(crate) initiate_idle_ping: bool,
    path_events: noq::PathEvents,
    config: MultipathConfig,
    policy: RoutePolicy,
    registry: ServerRouteRegistry,
    cmd_rx: mpsc::Receiver<ServerCommand>,
    event_tx: broadcast::Sender<MultipathEvent>,
    next_route_id: u64,
    active_primary: Option<PathId>,
    routes: HashMap<PathId, RouteMeta>,
    /// Paths demoted from `Primary` during promotion; excluded from ready
    /// backups until fresh post-demotion validation succeeds (`#1279`).
    demoted_awaiting_revalidation: HashSet<PathId>,
    /// Available arrived before establishment while another primary
    /// was still healthy. Only that primary's demotion can act on it.
    deferred_available: HashSet<PathId>,
    pending_remote_status: BoundedPendingRemoteStatus,
    last_capacity: Option<MultipathCapacity>,
    fresh_recovery: Option<FreshRecoveryNeed>,
    ignored_late_validations: u64,
    promotions: u64,
    retirements: u64,
}

/// Factory for a server-side multipath coordinator pair (`handle`, `driver`).
pub struct ServerMultipathCoordinator;

impl ServerMultipathCoordinator {
    /// Attaches a server multipath coordinator to an already-established multipath
    /// `connection`. Subscribes to `connection.path_events()` immediately before returning
    /// so no `PathEvent` can be missed.
    pub fn attach(
        connection: Connection,
        initial_owner: RouteOwner,
        registry: ServerRouteRegistry,
        policy: RoutePolicy,
        config: MultipathConfig,
    ) -> Result<(ServerMultipathHandle, ServerMultipathDriver), MultipathError> {
        config
            .validate()
            .map_err(|err| MultipathError::InvalidConfig(err.reason))?;
        if !connection.is_multipath_enabled() {
            return Err(MultipathError::MultipathNotNegotiated);
        }

        let path_events = connection.path_events();
        let (cmd_tx, cmd_rx) = mpsc::channel(config.channel_capacity);
        let (event_tx, _) = broadcast::channel(config.channel_capacity);
        let now = Instant::now();

        let initial_tuple = connection
            .path(PathId::ZERO)
            .and_then(|p| p.network_path().ok())
            .unwrap_or_else(|| FourTuple::from_remote(SocketAddr::from(([0, 0, 0, 0], 0))));
        let initial_progress = connection.path_progress(PathId::ZERO);

        let mut policy = policy;
        if let RouteOwner::Relay {
            association_id,
            generation,
        } = initial_owner
        {
            policy.advance_relay_generation(association_id, generation);
        }
        let permitted = policy.is_permitted(initial_owner);

        let mut routes = HashMap::new();
        routes.insert(
            PathId::ZERO,
            RouteMeta {
                route_id: RouteId(1),
                path_id: PathId::ZERO,
                owner: initial_owner,
                tuple: initial_tuple,
                preference: RoutePreference::default_for(initial_owner),
                role: PathRole::Primary,
                local_validated: true,
                remote_validated: true,
                local_status: PathStatus::Available,
                remote_status: Some(PathStatus::Available),
                permitted,
                superseded: false,
                dead: false,
                liveness: PathLiveness::new(now, initial_progress),
            },
        );

        let last_capacity = connection.multipath_capacity();
        let pending_cap = config.max_managed_routes;

        let (primary, observed) = tokio::sync::watch::channel(initial_owner);
        let (primary_route, observed_route) =
            tokio::sync::watch::channel((RouteId(1), initial_owner));
        let (observed_paths, observed_paths_rx) =
            tokio::sync::watch::channel(ObservedMultipathPaths {
                seq: 1,
                primary: Some((RouteId(1), initial_owner)),
                validated_backups: Vec::new(),
            });
        let mut initial_route_paths = HashMap::new();
        initial_route_paths.insert(1, PathId::ZERO);
        let (route_paths, route_paths_rx) = tokio::sync::watch::channel(initial_route_paths);
        let handle = ServerMultipathHandle {
            probes: None,
            primary: observed,
            primary_route: observed_route,
            observed_paths: observed_paths_rx,
            route_paths: route_paths_rx,
            conn: connection.clone(),
            cmd_tx,
            event_tx: event_tx.clone(),
        };
        let driver = ServerMultipathDriver {
            primary,
            primary_route,
            observed_paths,
            route_paths,
            initiate_idle_ping: true,
            conn: connection,
            path_events,
            config,
            policy,
            registry,
            cmd_rx,
            event_tx,
            next_route_id: 2,
            active_primary: Some(PathId::ZERO),
            routes,
            demoted_awaiting_revalidation: HashSet::new(),
            deferred_available: HashSet::new(),
            pending_remote_status: BoundedPendingRemoteStatus::new(pending_cap),
            last_capacity,
            fresh_recovery: None,
            ignored_late_validations: 0,
            promotions: 0,
            retirements: 0,
        };
        Ok((handle, driver))
    }
}

impl ServerMultipathDriver {
    /// Drives the server multipath coordinator until all handles drop or `shutdown()` is
    /// called. After the underlying QUIC connection closes, the driver stops polling timers
    /// and path events while continuing to answer `snapshot()` and `shutdown()` queries
    /// until handles are dropped.
    pub async fn run(mut self) {
        let mut tick = tokio::time::interval(self.config.timings.poll_tick);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut conn_closed = false;

        loop {
            if conn_closed {
                match self.cmd_rx.recv().await {
                    Some(ServerCommand::RelayFallback(_)) => {}
                    Some(ServerCommand::Snapshot { reply }) => {
                        let _ = reply.send(self.build_snapshot());
                    }
                    Some(ServerCommand::Shutdown { reply }) => {
                        let _ = reply.send(());
                        break;
                    }
                    Some(ServerCommand::ApplyPolicyCut { reply, .. }) => {
                        let need = self.fresh_recovery.clone().unwrap_or(FreshRecoveryNeed {
                            connection_stable_id: self.conn.stable_id(),
                            reason: FreshRecoveryReason::ConnectionClosed(
                                "connection closed".into(),
                            ),
                            retry_fresh_connection_permitted: true,
                            last_active_owner: self.active_owner(),
                            capacity_at_failure: self.conn.multipath_capacity(),
                        });
                        let _ = reply.send(Err(MultipathError::ConnectionFenced(need)));
                    }
                    None => break,
                }
                continue;
            }

            tokio::select! {
                biased;

                cmd = self.cmd_rx.recv() => {
                    match cmd {
                        Some(ServerCommand::RelayFallback(fallback)) => {
                            if self.fresh_recovery.is_none()
                                && let Some(id) = self.active_primary
                                && let Some(entry) = self.routes.get(&id)
                                && entry.is_validated_permitted_survivor(true)
                            {
                                fallback.probe(&self.conn, id, entry.owner);
                            }
                        }
                        Some(ServerCommand::ApplyPolicyCut { cut, reply }) => {
                            let res = self.handle_policy_cut(cut);
                            let _ = reply.send(res);
                        }
                        Some(ServerCommand::Snapshot { reply }) => {
                            let _ = reply.send(self.build_snapshot());
                        }
                        Some(ServerCommand::Shutdown { reply }) => {
                            let _ = reply.send(());
                            break;
                        }
                        None => break,
                    }
                }

                maybe_evt = self.path_events.next() => {
                    match maybe_evt {
                        Some(Ok(evt)) => self.handle_path_event(evt),
                        Some(Err(_lagged)) => self.reconcile_after_lag(),
                        None => conn_closed = true,
                    }
                }

                reason = self.conn.closed() => {
                    if self.fresh_recovery.is_none() {
                        let need = FreshRecoveryNeed {
                            connection_stable_id: self.conn.stable_id(),
                            reason: FreshRecoveryReason::ConnectionClosed(reason.to_string()),
                            retry_fresh_connection_permitted: true,
                            last_active_owner: self.active_owner(),
                            capacity_at_failure: self.conn.multipath_capacity(),
                        };
                        self.fresh_recovery = Some(need.clone());
                        let _ = self.event_tx.send(MultipathEvent::FreshRecoveryRequired(need));
                    }
                    conn_closed = true;
                }

                _ = tick.tick() => {
                    self.on_tick();
                }
            }
            self.reconcile_demoted_paths();
            self.publish_observed_paths();
        }
    }

    fn reconcile_demoted_paths(&mut self) {
        // ACKs may have been outstanding at demotion. A fresh on-path
        // response clears that doubt, even after we stop sampling the
        // previous primary. It cannot override a policy cut or retirement.
        let demoted: Vec<PathId> = self.demoted_awaiting_revalidation.iter().copied().collect();
        for pid in demoted {
            if let Some(entry) = self.routes.get_mut(&pid)
                && entry.is_validated_permitted_survivor(true)
                && let Some(p) = self.conn.path_progress(pid)
                && !p.abandoned
                && p.on_path_responses > entry.liveness.last_on_path_responses
            {
                entry.liveness.reset_healthy(Instant::now(), Some(p));
                entry.role = PathRole::Standby;
                self.demoted_awaiting_revalidation.remove(&pid);
            }
        }
    }

    fn publish_observed_paths(&self) {
        let primary = self
            .active_primary
            .and_then(|id| self.routes.get(&id))
            .map(|r| (r.route_id, r.owner));
        let mut validated_backups: Vec<(RouteId, RouteOwner)> = if self.fresh_recovery.is_some() {
            Vec::new()
        } else {
            self.routes
                .values()
                .filter(|e| {
                    Some(e.path_id) != self.active_primary
                        && e.role == PathRole::Standby
                        && e.is_healthy_survivor(true)
                        && !self.demoted_awaiting_revalidation.contains(&e.path_id)
                })
                .map(|e| (e.route_id, e.owner))
                .collect()
        };
        validated_backups.sort_by_key(|(route_id, _)| route_id.0);
        let mut current_route_paths = HashMap::with_capacity(self.routes.len());
        for entry in self.routes.values() {
            current_route_paths.insert(entry.route_id.0, entry.path_id);
        }
        self.route_paths.send_if_modified(|old| {
            if *old == current_route_paths {
                return false;
            }
            *old = current_route_paths;
            true
        });
        self.observed_paths.send_if_modified(|old| {
            if old.primary == primary && old.validated_backups == validated_backups {
                return false;
            }
            old.seq = old.seq.saturating_add(1);
            old.primary = primary;
            old.validated_backups = validated_backups;
            true
        });
    }

    fn alloc_route_id(&mut self) -> RouteId {
        let id = RouteId(self.next_route_id);
        self.next_route_id = self.next_route_id.saturating_add(1);
        id
    }

    fn active_owner(&self) -> Option<RouteOwner> {
        self.active_primary
            .and_then(|id| self.routes.get(&id))
            .map(|r| r.owner)
    }

    fn handle_path_event(&mut self, event: PathEvent) {
        match event {
            PathEvent::Established { id, .. } => self.on_path_established(id),
            PathEvent::RemoteStatus { id, status, .. } => self.on_remote_status(id, status),
            PathEvent::Abandoned { id, .. } => self.on_path_abandoned(id),
            PathEvent::Discarded { id, .. } => self.on_path_discarded(id),
            _ => {}
        }
        observe_credit_replenished(&self.conn, &mut self.last_capacity, &self.event_tx);
    }

    fn on_path_established(&mut self, id: PathId) {
        let now = Instant::now();
        let Some(path) = self.conn.path(id) else {
            return;
        };
        let Ok(tuple) = path.network_path() else {
            return;
        };
        let owner_opt = self.registry.classify(tuple);
        let permitted = owner_opt.is_some_and(|owner| self.policy.is_permitted(owner));

        // If unclassified or denied by live policy (including stale relay generations),
        // reject and retire immediately without ever announcing or scheduling data on it.
        let Some(owner) = owner_opt else {
            let _ = path.close();
            self.pending_remote_status.remove(&id);
            self.ignored_late_validations += 1;
            let _ = self.event_tx.send(MultipathEvent::LateValidationIgnored {
                path_id: id,
                owner: RouteOwner::Direct,
            });
            return;
        };

        if !permitted {
            let _ = path.close();
            self.pending_remote_status.remove(&id);
            self.ignored_late_validations += 1;
            self.retirements += 1;
            let _ = self.event_tx.send(MultipathEvent::PathRetired {
                path_id: id,
                owner,
                reason: RetireReason::PolicyCut,
            });
            return;
        }

        let remote_status = self
            .pending_remote_status
            .remove(&id)
            .or_else(|| path.remote_status());
        let progress = path.progress();
        let route_id = self.alloc_route_id();
        let entry = RouteMeta {
            route_id,
            path_id: id,
            owner,
            tuple,
            preference: RoutePreference::default_for(owner),
            role: PathRole::Standby,
            local_validated: true,
            remote_validated: true,
            local_status: path.status().unwrap_or(PathStatus::Backup),
            remote_status,
            permitted: true,
            superseded: false,
            dead: false,
            liveness: PathLiveness::new(now, progress),
        };
        self.routes.insert(id, entry);
        self.prune_retired_routes();

        shaman_pairing::traversal_event!("server QUIC validated path={id:?} owner={owner:?}");
        let _ = self.event_tx.send(MultipathEvent::PathValidatedBothEnds {
            route_id,
            path_id: id,
            owner,
        });

        // Advance relay generation monotonically on accepted relay path. If an older
        // generation of this association is currently `active_primary`, promote the
        // validated replacement FIRST before closing the superseded older path so
        // `active_primary` never points at a retiring path and traffic never stalls.
        let mut superseded_active_primary = false;
        if let RouteOwner::Relay {
            association_id,
            generation,
        } = owner
        {
            self.policy
                .advance_relay_generation(association_id, generation);
            superseded_active_primary =
                self.supersede_older_relay_generations(association_id, generation, id);
        }

        if superseded_active_primary {
            // Replacement already promoted and announced Available during supersession.
            return;
        }

        // Decide whether to promote immediately (e.g. client requested Available while
        // primary is unavailable) or confirm standby status (PATH_STATUS_BACKUP).
        let primary_is_unavailable = self.active_primary.is_none_or(|pid| {
            self.routes.get(&pid).is_none_or(|p| {
                !p.is_validated_permitted_survivor(false)
                    || p.remote_status == Some(PathStatus::Backup)
                    || p.liveness.suspect_since.is_some()
            })
        });

        if remote_status == Some(PathStatus::Available) && primary_is_unavailable {
            self.promote_path(id, PromotionReason::PeerStatusCoordination, true);
        } else if path.announce_status(PathStatus::Backup).is_ok()
            && let Some(e) = self.routes.get_mut(&id)
        {
            // Confirm server-side validation and standby acceptance with a fresh
            // PATH_STATUS_BACKUP frame (transmitted directly on validated `id` even if
            // the prior primary is silently dead).
            e.local_status = PathStatus::Backup;
            e.role = PathRole::Standby;
            if remote_status == Some(PathStatus::Available) {
                self.deferred_available.insert(id);
            }
        }
    }

    fn on_remote_status(&mut self, id: PathId, status: PathStatus) {
        let Some(entry) = self.routes.get_mut(&id) else {
            // RemoteStatus can arrive on Path 0 before the first packet of `id` establishes it.
            self.pending_remote_status.insert(id, status);
            return;
        };

        self.deferred_available.remove(&id);
        entry.remote_status = Some(status);
        entry.remote_validated = true;

        if !entry.is_validated_permitted_survivor(false) {
            return;
        }

        match status {
            PathStatus::Available => {
                let old_primary = self.active_primary;
                if old_primary != Some(id) {
                    self.promote_path(id, PromotionReason::PeerStatusCoordination, false);
                } else if let Some(path) = self.conn.path(id) {
                    if path.status().ok() != Some(PathStatus::Available) {
                        let _ = path.set_status(PathStatus::Available);
                    }
                    if let Some(e) = self.routes.get_mut(&id) {
                        e.local_status = PathStatus::Available;
                        e.role = PathRole::Primary;
                        e.liveness.suspect_since = None;
                        e.dead = false;
                    }
                }
            }
            PathStatus::Backup => {
                if self.active_primary == Some(id) {
                    if let Some(target) = self.deferred_primary() {
                        self.promote_path(target, PromotionReason::PeerStatusCoordination, false);
                    }
                } else if let Some(path) = self.conn.path(id) {
                    if path.status().ok() != Some(PathStatus::Backup) {
                        let _ = path.set_status(PathStatus::Backup);
                    }
                    if let Some(e) = self.routes.get_mut(&id) {
                        e.local_status = PathStatus::Backup;
                        if e.role == PathRole::Primary {
                            e.role = PathRole::Standby;
                        }
                    }
                }
            }
        }
    }

    fn on_path_abandoned(&mut self, id: PathId) {
        self.pending_remote_status.remove(&id);
        let owner = if let Some(entry) = self.routes.get_mut(&id) {
            let already_retiring = entry.is_retiring_or_retired();
            entry.role = PathRole::Retiring;
            entry.dead = true;
            entry.local_status = PathStatus::Backup;
            (!already_retiring).then_some(entry.owner)
        } else {
            None
        };

        if let Some(owner) = owner {
            self.retirements += 1;
            let _ = self.event_tx.send(MultipathEvent::PathRetired {
                path_id: id,
                owner,
                reason: RetireReason::RemoteAbandoned,
            });
        }

        if self.active_primary == Some(id) {
            self.active_primary = None;
            if let Some(survivor) = self.best_survivor_for_promotion(Some(id)) {
                self.promote_path(survivor, PromotionReason::PeerStatusCoordination, true);
            }
        }
    }

    fn on_path_discarded(&mut self, id: PathId) {
        self.pending_remote_status.remove(&id);
        if let Some(entry) = self.routes.get_mut(&id) {
            entry.role = PathRole::Retired;
            entry.dead = true;
        }
        self.prune_retired_routes();
    }

    fn reconcile_after_lag(&mut self) {
        self.pending_remote_status.prune_abandoned(&self.conn);
        for path_id in self.conn.path_ids() {
            if let Some(progress) = self.conn.path_progress(path_id) {
                if progress.abandoned {
                    if self
                        .routes
                        .get(&path_id)
                        .is_some_and(|e| !e.is_retiring_or_retired())
                    {
                        self.on_path_abandoned(path_id);
                    }
                } else if progress.validated && !self.routes.contains_key(&path_id) {
                    self.on_path_established(path_id);
                } else if let Some(remote) = progress.remote_status
                    && self
                        .routes
                        .get(&path_id)
                        .is_some_and(|e| e.remote_status != Some(remote))
                {
                    self.on_remote_status(path_id, remote);
                }
            }
        }
    }

    fn on_tick(&mut self) {
        let now = Instant::now();
        self.pending_remote_status.prune_abandoned(&self.conn);
        observe_credit_replenished(&self.conn, &mut self.last_capacity, &self.event_tx);

        let Some(primary_id) = self.active_primary else {
            return;
        };
        let Some(progress) = self.conn.path_progress(primary_id) else {
            return;
        };
        if progress.abandoned {
            self.on_path_abandoned(primary_id);
            return;
        }

        let sample = match self.routes.get_mut(&primary_id) {
            Some(entry) => {
                let idle_due = self.initiate_idle_ping
                    && now.saturating_duration_since(entry.liveness.last_progress_at)
                        >= self.config.timings.probe_interval
                    && now.saturating_duration_since(entry.liveness.last_probe_sent_at)
                        >= self.config.timings.probe_interval;
                let s = entry.liveness.sample_primary(
                    &self.conn,
                    primary_id,
                    progress,
                    now,
                    &self.config.timings,
                    idle_due,
                );
                if s.silence_elapsed.is_none() && entry.liveness.suspect_since.is_none() {
                    entry.dead = false;
                }
                s
            }
            None => return,
        };

        if let Some(elapsed) = sample.silence_elapsed {
            let _ = self.event_tx.send(MultipathEvent::PathSuspectSilent {
                path_id: primary_id,
                elapsed,
            });
            if let Some(entry) = self.routes.get_mut(&primary_id) {
                entry.role = PathRole::Suspect;
            }
            if let Some(survivor) = self.best_healthy_survivor(Some(primary_id)) {
                self.promote_path(survivor, PromotionReason::SuspectPrimarySilence, true);
            }
        }
    }

    fn promote_path(&mut self, target_id: PathId, reason: PromotionReason, announce: bool) {
        let Some(target_path) = self.conn.path(target_id) else {
            return;
        };
        let old_primary = self.active_primary;
        let now = Instant::now();

        let status_res = if announce {
            target_path.announce_status(PathStatus::Available)
        } else {
            target_path.set_status(PathStatus::Available)
        };
        if status_res.is_err() {
            return;
        }

        let other_ids: Vec<PathId> = self
            .routes
            .keys()
            .copied()
            .filter(|&id| id != target_id)
            .collect();
        for other_id in other_ids {
            if let Some(other_entry) = self.routes.get_mut(&other_id)
                && !other_entry.is_retiring_or_retired()
            {
                if let Some(other_path) = self.conn.path(other_id) {
                    let _ = if announce && Some(other_id) == old_primary {
                        other_path.announce_status(PathStatus::Backup)
                    } else {
                        other_path.set_status(PathStatus::Backup)
                    };
                }
                other_entry.local_status = PathStatus::Backup;
                if Some(other_id) == old_primary {
                    if other_entry.role == PathRole::Primary {
                        other_entry.role = PathRole::Standby;
                    }
                    self.demoted_awaiting_revalidation.insert(other_id);
                    if let Some(progress) = self.conn.path_progress(other_id) {
                        other_entry.liveness.last_on_path_responses = progress.on_path_responses;
                    }
                }
            }
        }

        let (route_id, owner) = if let Some(entry) = self.routes.get_mut(&target_id) {
            entry.local_status = PathStatus::Available;
            entry.role = PathRole::Primary;
            entry.dead = false;
            self.demoted_awaiting_revalidation.remove(&target_id);
            entry
                .liveness
                .reset_healthy(now, self.conn.path_progress(target_id));
            (entry.route_id, entry.owner)
        } else {
            return;
        };

        self.active_primary = Some(target_id);
        self.deferred_available.clear();
        shaman_pairing::traversal_event!(
            "server QUIC promoted path={target_id:?} owner={owner:?} reason={reason:?}"
        );
        self.primary.send_replace(owner);
        self.primary_route.send_replace((route_id, owner));
        self.promotions += 1;
        let _ = self.event_tx.send(MultipathEvent::PathPromoted {
            from: old_primary,
            to: target_id,
            owner,
            reason,
        });
    }

    fn deferred_primary(&self) -> Option<PathId> {
        // A fresh PATH_RESPONSE can make a demoted path a ready backup,
        // but cannot renew a scheduling decision from before the switch.
        self.deferred_available
            .iter()
            .filter_map(|id| self.routes.get(id))
            .filter(|e| e.is_validated_permitted_survivor(false))
            .max_by_key(|e| (e.preference, e.path_id))
            .map(|e| e.path_id)
    }

    fn best_healthy_survivor(&self, exclude: Option<PathId>) -> Option<PathId> {
        self.routes
            .values()
            .filter(|e| Some(e.path_id) != exclude && e.is_healthy_survivor(false))
            .max_by_key(|e| (e.preference, e.path_id))
            .map(|e| e.path_id)
    }

    /// Prefers a healthy validated permitted survivor, falling back to any validated
    /// permitted survivor (even if marked suspect) so a sole remaining permitted survivor
    /// is never stranded when cutting or abandoning the active primary.
    fn best_survivor_for_promotion(&self, exclude: Option<PathId>) -> Option<PathId> {
        self.best_healthy_survivor(exclude).or_else(|| {
            self.routes
                .values()
                .filter(|e| Some(e.path_id) != exclude && e.is_validated_permitted_survivor(false))
                .max_by_key(|e| (e.preference, e.path_id))
                .map(|e| e.path_id)
        })
    }

    /// Supersedes older generations of `association_id`. If an older generation is
    /// currently `active_primary`, promotes `keep_path` (or another permitted survivor)
    /// FIRST before closing the superseded path. Returns `true` when `keep_path` was
    /// promoted directly.
    fn supersede_older_relay_generations(
        &mut self,
        association_id: u64,
        new_generation: u64,
        keep_path: PathId,
    ) -> bool {
        let stale: Vec<PathId> = self
            .routes
            .values()
            .filter(|e| {
                e.path_id != keep_path
                    && !e.is_retiring_or_retired()
                    && matches!(
                        e.owner,
                        RouteOwner::Relay {
                            association_id: assoc,
                            generation,
                        } if assoc == association_id && generation < new_generation
                    )
            })
            .map(|e| e.path_id)
            .collect();

        if stale.is_empty() {
            return false;
        }

        for &id in &stale {
            if let Some(entry) = self.routes.get_mut(&id) {
                entry.superseded = true;
                entry.permitted = false;
            }
        }

        let mut promoted_keep_path = false;
        if self.active_primary.is_some_and(|pid| stale.contains(&pid)) {
            self.promote_path(keep_path, PromotionReason::PolicyCutFailover, true);
            promoted_keep_path = true;
        }

        for id in stale {
            if let Some(path) = self.conn.path(id)
                && path.close().is_ok()
                && let Some(entry) = self.routes.get_mut(&id)
            {
                entry.role = PathRole::Retiring;
                entry.dead = true;
                entry.local_status = PathStatus::Backup;
                self.retirements += 1;
                let _ = self.event_tx.send(MultipathEvent::PathRetired {
                    path_id: id,
                    owner: entry.owner,
                    reason: RetireReason::Superseded,
                });
            }
        }

        promoted_keep_path
    }

    fn handle_policy_cut(&mut self, cut: PolicyCut) -> Result<PolicyCutOutcome, MultipathError> {
        let terminal = self.policy.apply_cut(cut);
        let mut revoked_paths = Vec::new();
        let mut surviving_paths = Vec::new();

        for entry in self.routes.values_mut() {
            if entry.is_retiring_or_retired() {
                continue;
            }
            if terminal || !self.policy.is_permitted(entry.owner) {
                entry.permitted = false;
                revoked_paths.push(entry.path_id);
            } else if entry.is_validated_permitted_survivor(false) {
                surviving_paths.push(entry.path_id);
            }
        }

        if terminal {
            let reason = match cut {
                PolicyCut::PeerRemoved => FreshRecoveryReason::PeerRemoved,
                PolicyCut::ServingShutdown => FreshRecoveryReason::ServingShutdown,
                _ => FreshRecoveryReason::AllRoutesPolicyRevoked,
            };
            let need = self.fence_connection(reason, false, b"policy cut");
            let _ = self.event_tx.send(MultipathEvent::PolicyCutApplied {
                cut,
                revoked_paths: revoked_paths.clone(),
                surviving_paths: Vec::new(),
            });
            return Ok(PolicyCutOutcome {
                cut,
                revoked_paths,
                surviving_paths: Vec::new(),
                active_primary: None,
                fresh_recovery: Some(need),
            });
        }

        if surviving_paths.is_empty() {
            let need = self.fence_connection(
                FreshRecoveryReason::AllRoutesPolicyRevoked,
                true,
                b"all routes revoked",
            );
            let _ = self.event_tx.send(MultipathEvent::PolicyCutApplied {
                cut,
                revoked_paths: revoked_paths.clone(),
                surviving_paths: Vec::new(),
            });
            return Ok(PolicyCutOutcome {
                cut,
                revoked_paths,
                surviving_paths: Vec::new(),
                active_primary: None,
                fresh_recovery: Some(need),
            });
        }

        // Promote a permitted validated survivor (even if suspect when sole survivor)
        // BEFORE closing revoked paths so we never violate LastOpenPath or strand traffic.
        if self
            .active_primary
            .is_none_or(|pid| revoked_paths.contains(&pid))
            && let Some(survivor) = self.best_survivor_for_promotion(None)
        {
            self.promote_path(survivor, PromotionReason::PolicyCutFailover, true);
        }

        for id in &revoked_paths {
            if let Some(path) = self.conn.path(*id) {
                let _ = path.close();
            }
            if let Some(entry) = self.routes.get_mut(id) {
                entry.role = PathRole::Retiring;
                entry.dead = true;
                entry.local_status = PathStatus::Backup;
                self.retirements += 1;
                let _ = self.event_tx.send(MultipathEvent::PathRetired {
                    path_id: *id,
                    owner: entry.owner,
                    reason: RetireReason::PolicyCut,
                });
            }
        }

        let _ = self.event_tx.send(MultipathEvent::PolicyCutApplied {
            cut,
            revoked_paths: revoked_paths.clone(),
            surviving_paths: surviving_paths.clone(),
        });

        Ok(PolicyCutOutcome {
            cut,
            revoked_paths,
            surviving_paths,
            active_primary: self.active_primary,
            fresh_recovery: None,
        })
    }

    fn fence_connection(
        &mut self,
        reason: FreshRecoveryReason,
        retry_permitted: bool,
        wire_reason: &[u8],
    ) -> FreshRecoveryNeed {
        let need = FreshRecoveryNeed {
            connection_stable_id: self.conn.stable_id(),
            reason,
            retry_fresh_connection_permitted: retry_permitted,
            last_active_owner: self.active_owner(),
            capacity_at_failure: self.conn.multipath_capacity(),
        };
        self.active_primary = None;
        self.fresh_recovery = Some(need.clone());
        self.conn.close(1u32.into(), wire_reason);
        let _ = self
            .event_tx
            .send(MultipathEvent::FreshRecoveryRequired(need.clone()));
        need
    }

    fn prune_retired_routes(&mut self) {
        while self.routes.len() > self.config.max_managed_routes {
            let oldest_retired = self
                .routes
                .values()
                .filter(|e| e.role == PathRole::Retired)
                .min_by_key(|e| e.route_id)
                .map(|e| e.path_id);
            let Some(pid) = oldest_retired else {
                break;
            };
            self.routes.remove(&pid);
            self.demoted_awaiting_revalidation.remove(&pid);
            self.deferred_available.remove(&pid);
        }
    }

    fn build_snapshot(&self) -> MultipathSnapshot {
        build_multipath_snapshot(
            &self.conn,
            self.active_primary,
            self.routes.values(),
            &self.fresh_recovery,
            self.ignored_late_validations,
            self.promotions,
            self.retirements,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_remote_status_is_strictly_bounded() {
        let mut pending = BoundedPendingRemoteStatus::new(4);
        for i in 1..=10u32 {
            pending.insert(PathId::from(i), PathStatus::Backup);
        }
        assert_eq!(pending.len(), 4);
        assert!(pending.remove(&PathId::from(1u32)).is_none());
        assert_eq!(
            pending.remove(&PathId::from(10u32)),
            Some(PathStatus::Backup)
        );
    }
}
