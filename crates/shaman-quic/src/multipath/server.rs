//! Server-side QUIC multipath coordinator (#1186, Spec #1168).
//!
//! Responsibilities:
//! - Reject any attempt to open paths from the server (only the QUIC client opens paths).
//! - Validate incoming client-opened paths (`PathEvent::Established`), classify their
//!   [`RouteOwner`] / relay generation, and enforce [`RoutePolicy`] immediately.
//! - Announce validated standby status (`PATH_STATUS_BACKUP`) so the client has
//!   authenticated proof of server-side validation before promoting a path.
//! - Mirror client scheduling transitions (`PathEvent::RemoteStatus`) onto the server
//!   scheduler once a path is locally validated and permitted.
//! - Detect silent one-way or two-way failure on the server's active path independently
//!   of application output and fail over to a validated permitted survivor.
//! - Apply policy cuts (`DisableDirect`, `DisableRelay`, `RevokeRelayAssociation`,
//!   `SupersedeRelayGeneration`, `PeerRemoved`, `ServingShutdown`) immediately.

use std::{
    collections::HashMap,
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
        FreshRecoveryNeed, FreshRecoveryReason, ManagedRouteSnapshot, MultipathError,
        MultipathEvent, MultipathSnapshot, PathRole, PolicyCut, PolicyCutOutcome, PromotionReason,
        RetireReason, RouteDescriptor, RouteId, RouteOwner, RoutePolicy, RoutePreference,
    },
};

/// Thread-safe mapping from incoming remote/tuple addresses to [`RouteOwner`] on the server,
/// enabling policy enforcement and distinct relay generation tracking per path.
#[derive(Clone, Debug)]
pub struct ServerRouteRegistry {
    inner: Arc<RwLock<RegistryInner>>,
}

#[derive(Debug)]
struct RegistryInner {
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

    /// Classifies an incoming [`FourTuple`] into its [`RouteOwner`].
    pub fn classify(&self, tuple: FourTuple) -> Option<RouteOwner> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .by_remote
            .get(&tuple.remote())
            .copied()
            .or(guard.default_owner)
    }
}

enum ServerCommand {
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
    cmd_tx: mpsc::Sender<ServerCommand>,
    event_tx: broadcast::Sender<MultipathEvent>,
}

impl ServerMultipathHandle {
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

struct ServerPathEntry {
    route_id: RouteId,
    path_id: PathId,
    owner: RouteOwner,
    tuple: FourTuple,
    preference: RoutePreference,
    role: PathRole,
    local_validated: bool,
    remote_validated: bool,
    local_status: PathStatus,
    remote_status: Option<PathStatus>,
    permitted: bool,
    superseded: bool,
    dead: bool,
    last_largest_acked: Option<u64>,
    last_on_path_responses: u64,
    last_progress_at: Instant,
    last_probe_sent_at: Instant,
    suspect_since: Option<Instant>,
    probe_waiting_ack: bool,
}

impl ServerPathEntry {
    fn is_validated_permitted_survivor(&self) -> bool {
        self.local_validated
            && self.permitted
            && !self.superseded
            && !self.dead
            && !matches!(self.role, PathRole::Retiring | PathRole::Retired)
    }

    fn snapshot(&self) -> ManagedRouteSnapshot {
        ManagedRouteSnapshot {
            route_id: self.route_id,
            path_id: self.path_id,
            owner: self.owner,
            tuple: self.tuple,
            preference: self.preference,
            role: self.role,
            local_validated: self.local_validated,
            remote_validated: self.remote_validated,
            local_status: self.local_status,
            remote_status: self.remote_status,
            permitted: self.permitted,
            superseded: self.superseded,
            dead: self.dead,
        }
    }
}

/// Bounded driver task coordinating the server's QUIC multipath scheduler.
pub struct ServerMultipathDriver {
    conn: Connection,
    path_events: noq::PathEvents,
    config: MultipathConfig,
    policy: RoutePolicy,
    registry: ServerRouteRegistry,
    cmd_rx: mpsc::Receiver<ServerCommand>,
    event_tx: broadcast::Sender<MultipathEvent>,
    next_route_id: u64,
    active_primary: Option<PathId>,
    routes: HashMap<PathId, ServerPathEntry>,
    pending_remote_status: HashMap<PathId, PathStatus>,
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
            ServerPathEntry {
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
                last_largest_acked: initial_progress.and_then(|p| p.largest_acked_packet),
                last_on_path_responses: initial_progress.map_or(0, |p| p.on_path_responses),
                last_progress_at: now,
                last_probe_sent_at: now,
                suspect_since: None,
                probe_waiting_ack: false,
            },
        );

        let last_capacity = connection.multipath_capacity();

        let handle = ServerMultipathHandle {
            cmd_tx,
            event_tx: event_tx.clone(),
        };
        let driver = ServerMultipathDriver {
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
            pending_remote_status: HashMap::new(),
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
        }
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
        self.check_credit_replenished();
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
            self.ignored_late_validations += 1;
            let _ = self.event_tx.send(MultipathEvent::LateValidationIgnored {
                path_id: id,
                owner: RouteOwner::Direct,
            });
            return;
        };

        if !permitted {
            let _ = path.close();
            self.ignored_late_validations += 1;
            self.retirements += 1;
            let _ = self.event_tx.send(MultipathEvent::PathRetired {
                path_id: id,
                owner,
                reason: RetireReason::PolicyCut,
            });
            return;
        }

        // Advance relay generation monotonically on accepted relay path, superseding older
        // generations of the same association.
        if let RouteOwner::Relay {
            association_id,
            generation,
        } = owner
        {
            self.policy
                .advance_relay_generation(association_id, generation);
            self.supersede_older_relay_generations(association_id, generation, id);
        }

        let remote_status = self
            .pending_remote_status
            .remove(&id)
            .or_else(|| path.remote_status());
        let progress = path.progress();
        let route_id = self.alloc_route_id();
        let entry = ServerPathEntry {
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
            last_largest_acked: progress.and_then(|p| p.largest_acked_packet),
            last_on_path_responses: progress.map_or(0, |p| p.on_path_responses),
            last_progress_at: now,
            last_probe_sent_at: now,
            suspect_since: None,
            probe_waiting_ack: false,
        };
        self.routes.insert(id, entry);
        self.prune_retired_routes();

        let _ = self.event_tx.send(MultipathEvent::PathValidatedBothEnds {
            route_id,
            path_id: id,
            owner,
        });

        // Decide whether to promote immediately (e.g. client requested Available during
        // failover / emergency replacement) or confirm standby status (PATH_STATUS_BACKUP).
        let primary_is_unavailable = self.active_primary.is_none_or(|pid| {
            self.routes.get(&pid).is_none_or(|p| {
                !p.is_validated_permitted_survivor()
                    || p.remote_status == Some(PathStatus::Backup)
                    || p.suspect_since.is_some()
            })
        });

        if remote_status == Some(PathStatus::Available) && primary_is_unavailable {
            self.promote_path(id, PromotionReason::PeerStatusCoordination, true);
        } else {
            // Confirm server-side validation and standby acceptance with a fresh
            // PATH_STATUS_BACKUP frame so the client knows both endpoints validated `id`.
            if path.announce_status(PathStatus::Backup).is_ok()
                && let Some(e) = self.routes.get_mut(&id)
            {
                e.local_status = PathStatus::Backup;
                e.role = PathRole::Standby;
            }
        }
    }

    fn on_remote_status(&mut self, id: PathId, status: PathStatus) {
        let Some(entry) = self.routes.get_mut(&id) else {
            // RemoteStatus can arrive on Path 0 before the first packet of `id` establishes it.
            self.pending_remote_status.insert(id, status);
            return;
        };

        entry.remote_status = Some(status);
        entry.remote_validated = true;

        if !entry.is_validated_permitted_survivor() {
            return;
        }

        match status {
            PathStatus::Available => {
                // Client selected `id` as available/active. Promote `id` on the server
                // scheduler and demote any other path that the client marked Backup (or
                // the previous primary when switching active paths).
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
                        e.suspect_since = None;
                        e.dead = false;
                    }
                }
            }
            PathStatus::Backup => {
                // Client demoted `id` to Backup. If `id` is currently our primary and
                // another validated permitted path is already marked Available (by client
                // or locally), switch immediately.
                if self.active_primary == Some(id) {
                    if let Some(target) = self.best_client_available_survivor(Some(id)) {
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
            entry.role = PathRole::Retiring;
            entry.dead = true;
            entry.local_status = PathStatus::Backup;
            Some(entry.owner)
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
            if let Some(survivor) = self.best_healthy_survivor(Some(id)) {
                self.promote_path(survivor, PromotionReason::PeerStatusCoordination, true);
            }
        }
    }

    fn on_path_discarded(&mut self, id: PathId) {
        if let Some(entry) = self.routes.get_mut(&id) {
            entry.role = PathRole::Retired;
            entry.dead = true;
        }
        self.prune_retired_routes();
    }

    fn reconcile_after_lag(&mut self) {
        for path_id in self.conn.path_ids() {
            if let Some(progress) = self.conn.path_progress(path_id) {
                if progress.abandoned {
                    if self
                        .routes
                        .get(&path_id)
                        .is_some_and(|e| !matches!(e.role, PathRole::Retiring | PathRole::Retired))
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
        self.check_credit_replenished();

        // Monitor transport progress on active primary independently of application output.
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

        let mut silence_elapsed = None;
        if let Some(entry) = self.routes.get_mut(&primary_id) {
            let ack_advanced = progress.largest_acked_packet > entry.last_largest_acked;
            let challenge_advanced = progress.on_path_responses > entry.last_on_path_responses;
            if ack_advanced || challenge_advanced {
                entry.last_largest_acked = progress.largest_acked_packet;
                entry.last_on_path_responses = progress.on_path_responses;
                entry.last_progress_at = now;
                entry.suspect_since = None;
                entry.probe_waiting_ack = false;
                entry.dead = false;
            } else {
                // Periodically probe a quiet active path so liveness is measured
                // independently of application / agent output.
                if now.saturating_duration_since(entry.last_progress_at)
                    >= self.config.timings.probe_interval
                    && now.saturating_duration_since(entry.last_probe_sent_at)
                        >= self.config.timings.probe_interval
                    && let Some(path) = self.conn.path(primary_id)
                    && path.ping().is_ok()
                {
                    entry.last_probe_sent_at = now;
                    entry.probe_waiting_ack = true;
                }

                let unacked_outstanding = entry.probe_waiting_ack
                    || progress.in_flight_ack_eliciting > 0
                    || progress
                        .largest_acked_packet
                        .is_some_and(|acked| progress.next_packet_number > acked.saturating_add(1));

                if unacked_outstanding {
                    let since = *entry.suspect_since.get_or_insert(now);
                    let elapsed = now.saturating_duration_since(since);
                    if elapsed >= self.config.timings.suspect_silence_timeout {
                        silence_elapsed = Some(elapsed);
                    }
                }
            }
        }

        if let Some(elapsed) = silence_elapsed {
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

        // Demote every other non-abandoned path so the server scheduler focuses
        // traffic cleanly onto the promoted primary.
        let other_ids: Vec<PathId> = self
            .routes
            .keys()
            .copied()
            .filter(|&id| id != target_id)
            .collect();
        for other_id in other_ids {
            if let Some(other_entry) = self.routes.get_mut(&other_id)
                && !matches!(other_entry.role, PathRole::Retiring | PathRole::Retired)
            {
                if let Some(other_path) = self.conn.path(other_id) {
                    let _ = if announce && Some(other_id) == old_primary {
                        other_path.announce_status(PathStatus::Backup)
                    } else {
                        other_path.set_status(PathStatus::Backup)
                    };
                }
                other_entry.local_status = PathStatus::Backup;
                if other_entry.role == PathRole::Primary {
                    other_entry.role = PathRole::Standby;
                }
            }
        }

        let owner = if let Some(entry) = self.routes.get_mut(&target_id) {
            entry.local_status = PathStatus::Available;
            entry.role = PathRole::Primary;
            entry.suspect_since = None;
            entry.probe_waiting_ack = false;
            entry.last_progress_at = now;
            entry.last_probe_sent_at = now;
            if let Some(p) = self.conn.path_progress(target_id) {
                entry.last_largest_acked = p.largest_acked_packet;
                entry.last_on_path_responses = p.on_path_responses;
            }
            entry.owner
        } else {
            return;
        };

        self.active_primary = Some(target_id);
        self.promotions += 1;
        let _ = self.event_tx.send(MultipathEvent::PathPromoted {
            from: old_primary,
            to: target_id,
            owner,
            reason,
        });
    }

    fn best_client_available_survivor(&self, exclude: Option<PathId>) -> Option<PathId> {
        self.routes
            .values()
            .filter(|e| {
                Some(e.path_id) != exclude
                    && e.is_validated_permitted_survivor()
                    && e.remote_status == Some(PathStatus::Available)
            })
            .max_by_key(|e| (e.preference, e.path_id))
            .map(|e| e.path_id)
    }

    fn best_healthy_survivor(&self, exclude: Option<PathId>) -> Option<PathId> {
        self.routes
            .values()
            .filter(|e| {
                Some(e.path_id) != exclude
                    && e.is_validated_permitted_survivor()
                    && e.suspect_since.is_none()
            })
            .max_by_key(|e| (e.preference, e.path_id))
            .map(|e| e.path_id)
    }

    fn supersede_older_relay_generations(
        &mut self,
        association_id: u64,
        new_generation: u64,
        keep_path: PathId,
    ) {
        let stale: Vec<PathId> = self
            .routes
            .values()
            .filter(|e| {
                e.path_id != keep_path
                    && !matches!(e.role, PathRole::Retiring | PathRole::Retired)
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

        for id in stale {
            if let Some(entry) = self.routes.get_mut(&id) {
                entry.superseded = true;
                entry.permitted = false;
            }
            if let Some(path) = self.conn.path(id)
                && path.close().is_ok()
                && let Some(entry) = self.routes.get_mut(&id)
            {
                entry.role = PathRole::Retiring;
                entry.dead = true;
                self.retirements += 1;
                let _ = self.event_tx.send(MultipathEvent::PathRetired {
                    path_id: id,
                    owner: entry.owner,
                    reason: RetireReason::Superseded,
                });
            }
        }
    }

    fn handle_policy_cut(&mut self, cut: PolicyCut) -> Result<PolicyCutOutcome, MultipathError> {
        let terminal = self.policy.apply_cut(cut);
        let mut revoked_paths = Vec::new();
        let mut surviving_paths = Vec::new();

        for entry in self.routes.values_mut() {
            if matches!(entry.role, PathRole::Retiring | PathRole::Retired) {
                continue;
            }
            if terminal || !self.policy.is_permitted(entry.owner) {
                entry.permitted = false;
                revoked_paths.push(entry.path_id);
            } else if entry.is_validated_permitted_survivor() {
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

        // Promote a permitted validated survivor BEFORE closing revoked paths so we
        // never violate LastOpenPath or leave traffic stalled on a revoked primary.
        if self
            .active_primary
            .is_none_or(|pid| revoked_paths.contains(&pid))
            && let Some(survivor) = self.best_healthy_survivor(None)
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

    fn check_credit_replenished(&mut self) {
        let current = self.conn.multipath_capacity();
        if let (Some(prev), Some(curr)) = (self.last_capacity, current)
            && (curr.effective_max_path_id > prev.effective_max_path_id
                || curr.usable_replacement_paths > prev.usable_replacement_paths)
        {
            let _ = self
                .event_tx
                .send(MultipathEvent::CreditReplenished { capacity: curr });
        }
        self.last_capacity = current;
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
        }
    }

    fn build_snapshot(&self) -> MultipathSnapshot {
        let mut routes: Vec<_> = self
            .routes
            .values()
            .map(ServerPathEntry::snapshot)
            .collect();
        routes.sort_by_key(|r| r.route_id);
        MultipathSnapshot {
            connection_stable_id: self.conn.stable_id(),
            active_primary: self.active_primary,
            routes,
            capacity: self.conn.multipath_capacity(),
            fresh_recovery: self.fresh_recovery.clone(),
            ignored_late_validations: self.ignored_late_validations,
            promotions: self.promotions,
            retirements: self.retirements,
        }
    }
}
