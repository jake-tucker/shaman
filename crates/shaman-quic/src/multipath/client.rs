//! Client-side QUIC multipath coordinator and replacement-path reservation engine
//! (#1186, Spec #1168 shipping condition 4).
//!
//! Responsibilities:
//! - Open all additional QUIC multipath paths exclusively from the client.
//! - Track both path-ID credit and matching peer connection-ID credit
//!   ([`MultipathCapacity`]), enforcing `MultipathConfig::reserved_spare_paths` so
//!   non-emergency standby openings never consume the reserved spare slot(s).
//! - Retire dead, failed, superseded, and revoked routes to replenish credit while a
//!   route works, and NEVER abandon a validated permitted survivor to free IDs.
//! - Require validation at both endpoints (local `PathEvent::Established` + server
//!   `PathEvent::RemoteStatus` confirmation) before EVERY promotion (including emergency
//!   replacements), and coordinate both schedulers on promotion, failover, and switch-back.
//! - Measure transport liveness independently of application/agent output (without false
//!   triggers on ACK-only packets), organically probe surviving standbys as soon as the
//!   primary looks doubtful, and promote a healthy replacement at `suspect_silence_timeout`.
//! - Reject stale relay generations, cancelled/expired late validations, and revoked
//!   routes; cancel timed-out probes cleanly; produce an explicit [`FreshRecoveryNeed`]
//!   when no survivor remains and no replacement can be validated.

use std::{collections::HashMap, net::IpAddr, time::Instant};

use futures_util::StreamExt;
use noq::{Connection, MultipathCapacity, PathError, PathEvent, PathId, PathStatus};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::multipath::{
    config::MultipathConfig,
    model::{
        FreshRecoveryNeed, FreshRecoveryReason, MultipathError, MultipathEvent, MultipathSnapshot,
        ObservedMultipathPaths, PathRole, PolicyCut, PolicyCutOutcome, PromotionReason,
        RetireReason, RouteDescriptor, RouteId, RouteOwner, RoutePolicy, StaleRelayGeneration,
    },
    shared::{PathLiveness, RouteMeta, build_multipath_snapshot, observe_credit_replenished},
};

struct PendingPunch {
    live: Box<dyn Fn() -> bool + Send + Sync>,
    validated: Box<dyn FnOnce() + Send + Sync>,
}

// A false answer lets noq replace the path outside the coordinator. Only
// Shaman may allocate replacement credit and associate paths with a grant.
#[derive(Debug)]
struct RecoverInPlace;

impl noq::NetworkChangeHint for RecoverInPlace {
    fn is_path_recoverable(&self, _: PathId, _: noq::FourTuple) -> bool {
        true
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
struct NetworkState {
    paused: bool,
    change: Option<u64>,
}

/// Whether the requested network generation is usable for recovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkResume {
    Applied,
    /// Another change or a pause superseded the interface lookup.
    Superseded,
}

enum ClientCommand {
    RelayFallback {
        network: watch::Receiver<NetworkState>,
        fallback: crate::packet::RelayFallback,
    },
    ResumeNetwork {
        generation: u64,
        local_addresses: Option<Vec<IpAddr>>,
        reply: oneshot::Sender<Result<NetworkResume, MultipathError>>,
    },
    OpenRoute {
        network: watch::Receiver<NetworkState>,
        route: RouteDescriptor,
        promote_on_ready: bool,
        allow_consuming_spare: bool,
        punch: Option<PendingPunch>,
        reply: oneshot::Sender<Result<(RouteId, PathId), MultipathError>>,
    },
    WaitValidatedBothEnds {
        route_id: RouteId,
        reply: oneshot::Sender<Result<PathId, MultipathError>>,
    },
    CancelValidation {
        route_id: RouteId,
        reply: oneshot::Sender<Result<(), MultipathError>>,
    },
    PromoteRoute {
        route_id: RouteId,
        reply: oneshot::Sender<Result<PathId, MultipathError>>,
    },
    RevalidateAndSwitchBack {
        route_id: RouteId,
        reply: oneshot::Sender<Result<PathId, MultipathError>>,
    },
    MarkPathDoubtful {
        path_id: PathId,
        reply: oneshot::Sender<Result<(), MultipathError>>,
    },
    RetireDeadRoute {
        route_id: RouteId,
        reason: RetireReason,
        reply: oneshot::Sender<Result<(), MultipathError>>,
    },
    ReleaseLostStandby {
        owner: RouteOwner,
    },
    ReclaimDeadRoutes {
        reply: oneshot::Sender<Vec<PathId>>,
    },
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ObservedBackupPath {
    pub route_id: u64,
    pub path_id: PathId,
    pub owner: RouteOwner,
    replacing_primary: bool,
    pub state: shaman_protocol::BackupPathState,
    pub last_validation_at: Option<Instant>,
}

#[derive(Clone, Default)]
pub(crate) struct PacketStatus {
    closed: bool,
    resumed: Option<u64>,
    pub standby_credit: bool,
    pub relay_primary: bool,
    recovery_association: Option<u64>,
    pub primary_route_id: Option<u64>,
    pub primary_path_id: Option<PathId>,
    pub primary_last_progress_at: Option<Instant>,
    pub punch_from: Option<RouteOwner>,
    pub backup: Option<RouteOwner>,
    // A standby PATH_RESPONSE remains relevant across promotion of that
    // exact route, but not across a cut or a new association generation.
    pub backup_response: Option<(RouteOwner, Instant)>,
    pub backups: Vec<ObservedBackupPath>,
}

impl PacketStatus {
    pub(crate) fn owns_recovery_reserve(&self, owner: RouteOwner) -> bool {
        self.recovery_association
            .is_some_and(|id| owner.relay_association_id() == Some(id))
    }

    /// Once a replacement has spent the reserve, a failed direct path
    /// retained for switch-back cannot take over its work. Keep this lease
    /// until validation completes or a different primary actually takes over.
    pub(crate) fn needs_relay(&self, owner: RouteOwner) -> bool {
        !self.closed
            && (self.owns_recovery_reserve(owner)
                || (self.primary_path_id.is_none()
                    && self.backups.iter().any(|r| {
                        r.replacing_primary
                            && r.owner.relay_association_id() == owner.relay_association_id()
                    })))
    }
}

/// Cloneable control handle for [`ClientMultipathDriver`].
#[derive(Clone)]
pub struct ClientMultipathHandle {
    pub(crate) observed: watch::Receiver<PacketStatus>,
    pub(crate) observed_paths: watch::Receiver<ObservedMultipathPaths>,
    network: watch::Sender<NetworkState>,
    cmd_tx: mpsc::Sender<ClientCommand>,
    event_tx: broadcast::Sender<MultipathEvent>,
}

impl ClientMultipathHandle {
    pub(crate) fn relay_fallback(&self, fallback: crate::packet::RelayFallback) {
        // Don't delay relay control or carry a hint across a pause and resume.
        let _ = self.cmd_tx.try_send(ClientCommand::RelayFallback {
            network: self.network.subscribe(),
            fallback,
        });
    }

    /// Atomic watch over this connection's primary path and currently validated,
    /// permitted, ready standby backups (`#1279`).
    pub fn observed_paths(&self) -> watch::Receiver<ObservedMultipathPaths> {
        self.observed_paths.clone()
    }
    /// Opens a standby candidate path in [`PathStatus::Backup`] without disturbing the
    /// current primary path. Refuses to consume [`MultipathConfig::reserved_spare_paths`]
    /// while validated, permitted survivors exist.
    pub async fn open_standby(
        &self,
        route: RouteDescriptor,
    ) -> Result<(RouteId, PathId), MultipathError> {
        self.open_route(route, false, false, None).await
    }

    /// Opens a replacement candidate path (permitted to consume the reserved spare slot).
    /// If `promote_on_ready` is `true`, the coordinator automatically promotes it and
    /// coordinates both schedulers once validated at both ends.
    pub async fn open_replacement(
        &self,
        route: RouteDescriptor,
        promote_on_ready: bool,
    ) -> Result<(RouteId, PathId), MultipathError> {
        self.open_route(route, promote_on_ready, true, None).await
    }

    /// A speculative upgrade always leaves the reserved replacement credit.
    /// The driver rechecks demand in the same turn as bilateral promotion.
    pub(crate) async fn punch(
        &self,
        tuple: noq::FourTuple,
        live: impl Fn() -> bool + Send + Sync + 'static,
        validated: impl FnOnce() + Send + Sync + 'static,
    ) -> Result<PathId, MultipathError> {
        let route = RouteDescriptor::new(RouteOwner::PunchedDirect, tuple);
        let guard = PendingPunch {
            live: Box::new(live),
            validated: Box::new(validated),
        };
        let (id, _) = self.open_route(route, true, false, Some(guard)).await?;
        self.wait_validated_both_ends(id).await
    }

    #[cfg(feature = "test-support")]
    pub async fn test_punch(&self, remote: std::net::SocketAddr) -> Result<PathId, MultipathError> {
        self.punch(remote.into(), || true, || {}).await
    }

    async fn open_route(
        &self,
        route: RouteDescriptor,
        promote_on_ready: bool,
        allow_consuming_spare: bool,
        punch: Option<PendingPunch>,
    ) -> Result<(RouteId, PathId), MultipathError> {
        // Wait outside the driver while retaining the original watch
        // cursor, even if a pause and resume coalesce. Always go through
        // the driver so an earlier policy cut wins over a network change.
        let network = self.network.subscribe();
        let state = *network.borrow();
        if !state.paused && self.observed.borrow().resumed != state.change {
            let mut observed = self.observed.clone();
            let mut change = network.clone();
            tokio::select! {
                ready = observed.wait_for(|s| s.closed || s.resumed == state.change) => {
                    ready.map_err(|_| MultipathError::CoordinatorStopped)?;
                }
                _ = change.changed() => {}
            }
        }
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::OpenRoute {
                network,
                route,
                promote_on_ready,
                allow_consuming_spare,
                punch,
                reply: tx,
            })
            .await
            .map_err(|_| MultipathError::CoordinatorStopped)?;
        rx.await.map_err(|_| MultipathError::CoordinatorStopped)?
    }

    /// Waits until `route_id` has been validated at BOTH client and server (bounded by
    /// `config.timings.validation_timeout`), rejecting superseded, policy-cut, or timed-out
    /// candidates.
    pub async fn wait_validated_both_ends(
        &self,
        route_id: RouteId,
    ) -> Result<PathId, MultipathError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::WaitValidatedBothEnds {
                route_id,
                reply: tx,
            })
            .await
            .map_err(|_| MultipathError::CoordinatorStopped)?;
        rx.await.map_err(|_| MultipathError::CoordinatorStopped)?
    }

    /// Convenience helper: opens a standby path and waits for both endpoints to validate it.
    pub async fn open_and_validate_standby(
        &self,
        route: RouteDescriptor,
    ) -> Result<(RouteId, PathId), MultipathError> {
        let (route_id, _path_id) = self.open_standby(route).await?;
        let path_id = self.wait_validated_both_ends(route_id).await?;
        Ok((route_id, path_id))
    }

    /// Cancels/supersedes an in-flight validation attempt so any late completion is ignored
    /// and the abandoned path ID is retired to replenish credit.
    pub async fn cancel_validation(&self, route_id: RouteId) -> Result<(), MultipathError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::CancelValidation {
                route_id,
                reply: tx,
            })
            .await
            .map_err(|_| MultipathError::CoordinatorStopped)?;
        rx.await.map_err(|_| MultipathError::CoordinatorStopped)?
    }

    /// Promotes a route that is already validated at both ends and permitted by policy,
    /// updating both client and server schedulers.
    pub async fn promote_route(&self, route_id: RouteId) -> Result<PathId, MultipathError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::PromoteRoute {
                route_id,
                reply: tx,
            })
            .await
            .map_err(|_| MultipathError::CoordinatorStopped)?;
        rx.await.map_err(|_| MultipathError::CoordinatorStopped)?
    }

    /// Revalidates an existing demoted path via on-path `PATH_CHALLENGE` / `PATH_RESPONSE`
    /// and promotes it back to primary on both schedulers only after fresh bidirectional
    /// proof arrives on that exact tuple.
    pub async fn revalidate_and_switch_back(
        &self,
        route_id: RouteId,
    ) -> Result<PathId, MultipathError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::RevalidateAndSwitchBack {
                route_id,
                reply: tx,
            })
            .await
            .map_err(|_| MultipathError::CoordinatorStopped)?;
        rx.await.map_err(|_| MultipathError::CoordinatorStopped)?
    }

    /// Publish suspension and any change of network together. A change
    /// invalidates old evidence even when we cannot send a probe yet.
    pub fn update_network(&self, foreground: bool, change: Option<u64>) {
        self.network.send_if_modified(|current| {
            let next = NetworkState {
                paused: !foreground,
                change: change.or(current.change),
            };
            if *current == next {
                return false;
            }
            *current = next;
            true
        });
    }

    pub(crate) fn paused(&self) -> bool {
        self.network.borrow().paused
    }

    pub(crate) fn needs_resume(&self, generation: u64) -> bool {
        let state = *self.network.borrow();
        !state.paused
            && state.change == Some(generation)
            && self.observed.borrow().resumed != Some(generation)
    }

    /// Recheck paths once per change.
    /// Unknown local addresses allow recovery but give no evidence of source loss.
    pub async fn resume_network(
        &self,
        generation: u64,
        local_addresses: Option<Vec<IpAddr>>,
    ) -> Result<NetworkResume, MultipathError> {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::ResumeNetwork {
                generation,
                local_addresses,
                reply,
            })
            .await
            .map_err(|_| MultipathError::CoordinatorStopped)?;
        rx.await.map_err(|_| MultipathError::CoordinatorStopped)?
    }

    /// Signals that `path_id` looks doubtful: immediately probes both `path_id` and every
    /// validated permitted survivor together and starts suspect silence tracking.
    pub async fn mark_path_doubtful(&self, path_id: PathId) -> Result<(), MultipathError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::MarkPathDoubtful { path_id, reply: tx })
            .await
            .map_err(|_| MultipathError::CoordinatorStopped)?;
        rx.await.map_err(|_| MultipathError::CoordinatorStopped)?
    }

    /// Transport EOF makes this exact generation unusable. A primary may
    /// spend the reserve immediately. A standby must get new credit before
    /// consuming its one-shot recovery credential.
    pub(crate) async fn replenish_relay_credit(&self, owner: RouteOwner) -> Option<()> {
        let mut observed = self.observed.clone();
        let ready =
            |s: &PacketStatus| s.closed || s.owns_recovery_reserve(owner) || s.standby_credit;
        if !ready(&observed.borrow()) {
            self.cmd_tx
                .send(ClientCommand::ReleaseLostStandby { owner })
                .await
                .ok()?;
        }
        let state = observed.wait_for(ready).await.ok()?;
        (!state.closed).then_some(())
    }

    /// Retires a dead, failed, superseded, or revoked route to replenish path-ID and
    /// peer-CID credit. Refuses to abandon a healthy validated permitted survivor.
    pub async fn retire_dead_route(
        &self,
        route_id: RouteId,
        reason: RetireReason,
    ) -> Result<(), MultipathError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::RetireDeadRoute {
                route_id,
                reason,
                reply: tx,
            })
            .await
            .map_err(|_| MultipathError::CoordinatorStopped)?;
        rx.await.map_err(|_| MultipathError::CoordinatorStopped)?
    }

    /// Retires all currently dead, failed, superseded, or revoked routes (never touching
    /// validated permitted survivors) and returns the retired [`PathId`]s.
    pub async fn reclaim_dead_routes(&self) -> Result<Vec<PathId>, MultipathError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::ReclaimDeadRoutes { reply: tx })
            .await
            .map_err(|_| MultipathError::CoordinatorStopped)?;
        rx.await.map_err(|_| MultipathError::CoordinatorStopped)
    }

    /// Synchronous membership changes cannot wait on a full queue. The
    /// caller cuts the entire connection if we cannot enqueue the fence.
    pub(crate) fn disable_direct(&self) -> bool {
        self.cmd_tx
            .try_send(ClientCommand::ApplyPolicyCut {
                cut: PolicyCut::DisableDirect,
                reply: oneshot::channel().0,
            })
            .is_ok()
    }

    /// Applies a [`PolicyCut`] immediately on the client connection.
    pub async fn apply_policy_cut(
        &self,
        cut: PolicyCut,
    ) -> Result<PolicyCutOutcome, MultipathError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::ApplyPolicyCut { cut, reply: tx })
            .await
            .map_err(|_| MultipathError::CoordinatorStopped)?;
        rx.await.map_err(|_| MultipathError::CoordinatorStopped)?
    }

    /// Returns a point-in-time snapshot of managed routes, live replacement capacity,
    /// and any [`FreshRecoveryNeed`].
    pub async fn snapshot(&self) -> Result<MultipathSnapshot, MultipathError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::Snapshot { reply: tx })
            .await
            .map_err(|_| MultipathError::CoordinatorStopped)?;
        rx.await.map_err(|_| MultipathError::CoordinatorStopped)
    }

    /// Subscribes to bounded client multipath lifecycle events.
    pub fn subscribe_events(&self) -> broadcast::Receiver<MultipathEvent> {
        self.event_tx.subscribe()
    }

    /// Stops the client coordinator driver cleanly without closing the underlying connection.
    pub async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(ClientCommand::Shutdown { reply: tx })
            .await
            .is_ok()
        {
            let _ = rx.await;
        }
    }
}

struct PendingRevalidation {
    previous_role: PathRole,
    baseline_responses: u64,
    started_at: Instant,
    waiters: Vec<oneshot::Sender<Result<PathId, MultipathError>>>,
}

struct ClientPathEntry {
    meta: RouteMeta,
    promote_on_ready: bool,
    punch: Option<PendingPunch>,
    opened_at: Instant,
    standby_response: Option<Instant>,
    /// A demotion or network change invalidates old on-path evidence.
    needs_fresh_validation: bool,
    validation_waiters: Vec<oneshot::Sender<Result<PathId, MultipathError>>>,
    revalidation: Option<PendingRevalidation>,
}

impl ClientPathEntry {
    fn is_both_ends_validated(&self) -> bool {
        self.meta.is_both_ends_validated()
    }

    fn is_validated_permitted_survivor(&self) -> bool {
        self.meta.is_validated_permitted_survivor(true)
    }

    fn is_pending_relay_replacement(&self) -> bool {
        self.promote_on_ready
            && self.meta.owner.is_relay()
            && self.meta.role == PathRole::Validating
            && !self.meta.dead
            && !self.meta.is_stale_or_blocked_for_late_event()
    }

    fn is_healthy_survivor(&self) -> bool {
        self.meta.is_healthy_survivor(true)
    }

    // A newly outstanding ACK starts a silence window. It is not
    // evidence of loss until the coordinator actually probes for doubt.
    fn primary_in_doubt(&self) -> bool {
        self.meta.liveness.organic_doubt_probed || !self.is_validated_permitted_survivor()
    }

    fn can_probe_standby(&self) -> bool {
        self.is_validated_permitted_survivor()
            && self.revalidation.is_none()
            && !self.meta.liveness.probe_waiting_ack
    }

    fn ready_backup(&self) -> bool {
        self.meta.role == PathRole::Standby
            && self.is_healthy_survivor()
            && !self.needs_fresh_validation
    }

    fn accepts_peer_promotion(&self) -> bool {
        self.is_validated_permitted_survivor() && !self.needs_fresh_validation
    }

    fn resolve_validation_waiters(&mut self, result: Result<PathId, MultipathError>) {
        self.punch = None;
        for waiter in self.validation_waiters.drain(..) {
            let _ = waiter.send(result.clone());
        }
    }

    fn resolve_revalidation_waiters(&mut self, result: Result<PathId, MultipathError>) {
        if let Some(reval) = self.revalidation.take() {
            for waiter in reval.waiters {
                let _ = waiter.send(result.clone());
            }
        }
    }
}

/// Bounded driver task coordinating client-side multipath opening, validation,
/// scheduler coordination, silence failover, credit replenishment, and recovery fencing.
pub struct ClientMultipathDriver {
    conn: Connection,
    path_events: noq::PathEvents,
    config: MultipathConfig,
    policy: RoutePolicy,
    // Whether a relay carries work and whether a validated relay stands by.
    observed: watch::Sender<PacketStatus>,
    observed_paths: watch::Sender<ObservedMultipathPaths>,
    network: watch::Receiver<NetworkState>,
    resumed: Option<u64>,
    last_idle_batch: Instant,
    cmd_rx: mpsc::Receiver<ClientCommand>,
    event_tx: broadcast::Sender<MultipathEvent>,
    next_route_id: u64,
    active_primary: Option<PathId>,
    source_lost_primary: Option<PathId>,
    local_switch_pending_since: Option<Instant>,
    routes: HashMap<PathId, ClientPathEntry>,
    route_to_path: HashMap<RouteId, PathId>,
    last_capacity: Option<MultipathCapacity>,
    fresh_recovery: Option<FreshRecoveryNeed>,
    ignored_late_validations: u64,
    promotions: u64,
    retirements: u64,
}

/// Factory for a client-side multipath coordinator pair (`handle`, `driver`).
pub struct ClientMultipathCoordinator;

impl ClientMultipathCoordinator {
    /// Attaches a client multipath coordinator to an already-established multipath
    /// `connection`. Returns `(handle, driver, initial_route_id)`.
    pub fn attach(
        connection: Connection,
        initial_route: RouteDescriptor,
        policy: RoutePolicy,
        config: MultipathConfig,
    ) -> Result<(ClientMultipathHandle, ClientMultipathDriver, RouteId), MultipathError> {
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
        let initial_progress = connection.path_progress(PathId::ZERO);

        let mut policy = policy;
        if let RouteOwner::Relay {
            association_id,
            generation,
        } = initial_route.owner
        {
            policy.advance_relay_generation(association_id, generation);
        }
        let permitted = policy.is_permitted(initial_route.owner);

        let initial_route_id = RouteId(1);
        let mut routes = HashMap::new();
        routes.insert(
            PathId::ZERO,
            ClientPathEntry {
                meta: RouteMeta {
                    route_id: initial_route_id,
                    path_id: PathId::ZERO,
                    owner: initial_route.owner,
                    tuple: initial_route.tuple,
                    preference: initial_route.preference,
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
                promote_on_ready: false,
                punch: None,
                opened_at: now,
                standby_response: None,
                needs_fresh_validation: false,
                validation_waiters: Vec::new(),
                revalidation: None,
            },
        );
        let mut route_to_path = HashMap::new();
        route_to_path.insert(initial_route_id, PathId::ZERO);

        let last_capacity = connection.multipath_capacity();
        let (observed, rx) = watch::channel(PacketStatus {
            relay_primary: initial_route.owner.is_relay(),
            recovery_association: initial_route.owner.relay_association_id(),
            primary_route_id: Some(initial_route_id.0),
            primary_path_id: Some(PathId::ZERO),
            primary_last_progress_at: Some(now),
            ..Default::default()
        });
        let (observed_paths, observed_paths_rx) = watch::channel(ObservedMultipathPaths {
            seq: 1,
            primary: Some((initial_route_id, initial_route.owner)),
            validated_backups: Vec::new(),
        });
        let (network_tx, network) = watch::channel(NetworkState::default());
        let handle = ClientMultipathHandle {
            observed: rx,
            observed_paths: observed_paths_rx,
            network: network_tx,
            cmd_tx,
            event_tx: event_tx.clone(),
        };
        let driver = ClientMultipathDriver {
            observed,
            observed_paths,
            network,
            resumed: None,
            last_idle_batch: now,
            conn: connection,
            path_events,
            config,
            policy,
            cmd_rx,
            event_tx,
            next_route_id: 2,
            active_primary: Some(PathId::ZERO),
            source_lost_primary: None,
            local_switch_pending_since: None,
            routes,
            route_to_path,
            last_capacity,
            fresh_recovery: None,
            ignored_late_validations: 0,
            promotions: 0,
            retirements: 0,
        };
        Ok((handle, driver, initial_route_id))
    }
}

impl ClientMultipathDriver {
    /// Drives the client multipath coordinator until all handles drop or `shutdown()` is
    /// called. After the underlying QUIC connection closes, the driver stops polling timers
    /// and path events while continuing to answer `snapshot()` and `shutdown()` queries
    /// until handles are dropped.
    pub async fn run(mut self) {
        let mut tick = tokio::time::interval(self.config.timings.poll_tick);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut conn_closed = false;
        let mut confirmed = false;

        loop {
            self.publish_status(conn_closed);
            if conn_closed {
                match self.cmd_rx.recv().await {
                    Some(ClientCommand::Snapshot { reply }) => {
                        let _ = reply.send(self.build_snapshot());
                    }
                    Some(ClientCommand::Shutdown { reply }) => {
                        let _ = reply.send(());
                        break;
                    }
                    Some(cmd) => self.reply_fenced_command(cmd),
                    None => break,
                }
                continue;
            }

            tokio::select! {
                biased;

                result = self.network.changed() => {
                    if result.is_err() { break; }
                    if self.awaiting_network() && self.fresh_recovery.is_none() {
                        self.cancel_pending_validations();
                        self.invalidate_network();
                    }
                }

                cmd = self.cmd_rx.recv() => {
                    match cmd {
                        Some(ClientCommand::RelayFallback { network, fallback }) => {
                            if self.fresh_recovery.is_none()
                                && self.network_is_current(&network)
                                && let Some(id) = self.active_primary
                                && let Some(entry) = self.routes.get(&id)
                                && entry.is_validated_permitted_survivor()
                            {
                                fallback.probe(&self.conn, id, entry.meta.owner);
                            }
                        }
                        Some(ClientCommand::OpenRoute {
                            network,
                            route,
                            promote_on_ready,
                            allow_consuming_spare,
                            punch,
                            reply,
                        }) => {
                            if reply.is_closed() { continue; }
                            let res = self.handle_open_route(&network, route, promote_on_ready, allow_consuming_spare, punch);
                            if let Err(Ok((id, _))) = reply.send(res) {
                                let _ = self.handle_cancel_validation(id);
                            }
                        }
                        Some(ClientCommand::WaitValidatedBothEnds { route_id, reply }) => {
                            self.handle_wait_validated(route_id, reply);
                        }
                        Some(ClientCommand::CancelValidation { route_id, reply }) => {
                            let res = self.handle_cancel_validation(route_id);
                            let _ = reply.send(res);
                        }
                        Some(ClientCommand::PromoteRoute { route_id, reply }) => {
                            let res = self.handle_promote_route(route_id);
                            let _ = reply.send(res);
                        }
                        Some(ClientCommand::RevalidateAndSwitchBack { route_id, reply }) => {
                            self.handle_revalidate_and_switch_back(route_id, reply);
                        }
                        Some(ClientCommand::ResumeNetwork { generation, local_addresses, reply }) => {
                            if !reply.is_closed() {
                                let result = self.resume_network(generation, local_addresses.as_deref());
                                let _ = reply.send(result);
                            }
                        }
                        Some(ClientCommand::MarkPathDoubtful { path_id, reply }) => {
                            let res = self.handle_mark_path_doubtful(path_id);
                            let _ = reply.send(res);
                        }
                        Some(ClientCommand::RetireDeadRoute {
                            route_id,
                            reason,
                            reply,
                        }) => {
                            let res = self.handle_retire_dead_route(route_id, reason);
                            let _ = reply.send(res);
                        }
                        Some(ClientCommand::ReleaseLostStandby { owner }) => {
                            // Check the exact lease and role here: a promotion
                            // can race the packet pump observing EOF.
                            if self.observed.borrow().owns_recovery_reserve(owner) {
                                continue;
                            }
                            if let Some(id) = self.routes.values().find_map(|e| {
                                (e.meta.owner == owner
                                    && Some(e.meta.path_id) != self.active_primary
                                    && !e.meta.is_retiring_or_retired())
                                    .then_some(e.meta.path_id)
                            }) {
                                let _ = self.try_close_path(id, RetireReason::DeadRoute);
                            }
                        }
                        Some(ClientCommand::ReclaimDeadRoutes { reply }) => {
                            let retired = self.reclaim_dead_routes();
                            let _ = reply.send(retired);
                        }
                        Some(ClientCommand::ApplyPolicyCut { cut, reply }) => {
                            let res = self.handle_policy_cut(cut);
                            let _ = reply.send(res);
                        }
                        Some(ClientCommand::Snapshot { reply }) => {
                            let _ = reply.send(self.build_snapshot());
                        }
                        Some(ClientCommand::Shutdown { reply }) => {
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
                        self.fail_all_waiters(MultipathError::ConnectionFenced(need.clone()));
                        self.fresh_recovery = Some(need.clone());
                        let _ = self.event_tx.send(MultipathEvent::FreshRecoveryRequired(need));
                    }
                    conn_closed = true;
                }

                Ok(()) = self.conn.handshake_confirmed(), if !confirmed => {
                    confirmed = true;
                }

                _ = tick.tick() => {
                    self.on_tick(confirmed);
                }
            }
        }
    }

    fn reply_fenced_command(&self, cmd: ClientCommand) {
        let need = self.fresh_recovery.clone().unwrap_or(FreshRecoveryNeed {
            connection_stable_id: self.conn.stable_id(),
            reason: FreshRecoveryReason::ConnectionClosed("connection closed".into()),
            retry_fresh_connection_permitted: true,
            last_active_owner: self.active_owner(),
            capacity_at_failure: self.conn.multipath_capacity(),
        });
        let err = MultipathError::ConnectionFenced(need);
        match cmd {
            ClientCommand::OpenRoute { reply, .. } => {
                let _ = reply.send(Err(err));
            }
            ClientCommand::WaitValidatedBothEnds { reply, .. } => {
                let _ = reply.send(Err(err));
            }
            ClientCommand::CancelValidation { reply, .. } => {
                let _ = reply.send(Err(err));
            }
            ClientCommand::PromoteRoute { reply, .. } => {
                let _ = reply.send(Err(err));
            }
            ClientCommand::RevalidateAndSwitchBack { reply, .. } => {
                let _ = reply.send(Err(err));
            }
            ClientCommand::ResumeNetwork { reply, .. } => {
                let _ = reply.send(Err(err));
            }
            ClientCommand::MarkPathDoubtful { reply, .. } => {
                let _ = reply.send(Err(err));
            }
            ClientCommand::RetireDeadRoute { reply, .. } => {
                let _ = reply.send(Err(err));
            }
            ClientCommand::ReleaseLostStandby { .. } | ClientCommand::RelayFallback { .. } => {}
            ClientCommand::ReclaimDeadRoutes { reply } => {
                let _ = reply.send(Vec::new());
            }
            ClientCommand::ApplyPolicyCut { reply, .. } => {
                let _ = reply.send(Err(err));
            }
            ClientCommand::Snapshot { reply } => {
                let _ = reply.send(self.build_snapshot());
            }
            ClientCommand::Shutdown { reply } => {
                let _ = reply.send(());
            }
        }
    }

    fn alloc_route_id(&mut self) -> RouteId {
        let id = RouteId(self.next_route_id);
        self.next_route_id = self.next_route_id.saturating_add(1);
        id
    }

    fn publish_status(&self, conn_closed: bool) {
        let closed = conn_closed || self.fresh_recovery.is_some();
        let relay_primary = self.active_owner().is_some_and(|o| o.is_relay());
        let recovery_association = self.recovery_association();
        let (primary_route_id, primary_path_id, primary_last_progress_at) = self
            .active_primary
            .and_then(|id| self.routes.get(&id))
            .map(|r| {
                (
                    Some(r.meta.route_id.0),
                    Some(r.meta.path_id),
                    Some(r.meta.liveness.last_progress_at),
                )
            })
            .unwrap_or((None, None, None));
        let mut backups: Vec<ObservedBackupPath> = self
            .routes
            .values()
            .filter(|e| {
                Some(e.meta.path_id) != self.active_primary
                    && !e.meta.is_retiring_or_retired()
                    && !e.meta.superseded
                    && !e.meta.dead
            })
            .map(|e| {
                let state = if e.needs_fresh_validation
                    && e.meta.permitted
                    && e.meta.liveness.probe_waiting_ack
                {
                    shaman_protocol::BackupPathState::AwaitingValidation
                } else if e.ready_backup() {
                    shaman_protocol::BackupPathState::Ready
                } else if !e.is_both_ends_validated() && e.meta.permitted {
                    shaman_protocol::BackupPathState::AwaitingValidation
                } else {
                    shaman_protocol::BackupPathState::Unavailable
                };
                let last_validation_at = e.standby_response.or_else(|| {
                    e.is_both_ends_validated()
                        .then_some(e.meta.liveness.last_progress_at)
                });
                ObservedBackupPath {
                    route_id: e.meta.route_id.0,
                    path_id: e.meta.path_id,
                    owner: e.meta.owner,
                    replacing_primary: e.is_pending_relay_replacement(),
                    state,
                    last_validation_at,
                }
            })
            .collect();
        backups.sort_by_key(|b| b.route_id);
        let relay = self.routes.values().find(|e| {
            self.fresh_recovery.is_none()
                && e.meta.owner.is_relay()
                && if relay_primary {
                    // Outstanding data on a newly promoted primary can be
                    // awaiting its first ACK while both schedulers switch.
                    Some(e.meta.path_id) == self.active_primary
                        && e.is_validated_permitted_survivor()
                } else {
                    e.ready_backup()
                }
        });
        let punch_from = relay
            .filter(|_| relay_primary && self.policy.is_permitted(RouteOwner::PunchedDirect))
            .map(|e| e.meta.owner);
        let backup = relay.filter(|_| !relay_primary).map(|e| e.meta.owner);
        let backup_response = relay.and_then(|e| Some((e.meta.owner, e.standby_response?)));
        let standby_credit = !closed
            && self.last_capacity.is_some_and(|capacity| {
                capacity.usable_replacement_paths > self.config.reserved_spare_paths
            });
        self.observed.send_if_modified(|old| {
            // Updating transport evidence alone need not wake the UI, unless
            // primary/backup membership or readiness changed.
            let backups_changed = old.backups.len() != backups.len()
                || old.backups.iter().zip(backups.iter()).any(|(a, b)| {
                    a.route_id != b.route_id
                        || a.owner != b.owner
                        || a.state != b.state
                        || a.replacing_primary != b.replacing_primary
                });
            let changed = old.closed != closed
                || old.resumed != self.resumed
                || old.standby_credit != standby_credit
                || old.punch_from != punch_from
                || old.relay_primary != relay_primary
                || old.recovery_association != recovery_association
                || old.primary_route_id != primary_route_id
                || old.backup != backup
                || backups_changed;
            *old = PacketStatus {
                closed,
                resumed: self.resumed,
                standby_credit,
                relay_primary,
                recovery_association,
                primary_route_id,
                primary_path_id,
                primary_last_progress_at,
                punch_from,
                backup,
                backup_response,
                backups,
            };
            changed
        });
        let primary = self
            .active_primary
            .and_then(|id| self.routes.get(&id))
            .map(|r| (r.meta.route_id, r.meta.owner));
        let mut validated_backups: Vec<(RouteId, RouteOwner)> = if self.fresh_recovery.is_some() {
            Vec::new()
        } else {
            self.routes
                .values()
                .filter(|e| Some(e.meta.path_id) != self.active_primary && e.ready_backup())
                .map(|e| (e.meta.route_id, e.meta.owner))
                .collect()
        };
        validated_backups.sort_by_key(|(route_id, _)| route_id.0);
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

    fn active_owner(&self) -> Option<RouteOwner> {
        self.active_primary
            .and_then(|id| self.routes.get(&id))
            .map(|r| r.meta.owner)
    }

    /// Reserve credit belongs to the primary. During a handoff there can
    /// be no primary while several permitted paths await fresh proof.
    /// Only a sole surviving relay can claim that credit in the gap.
    fn recovery_association(&self) -> Option<u64> {
        if let Some(owner) = self.active_owner() {
            return owner.relay_association_id();
        }
        let mut owners = self
            .routes
            .values()
            .filter(|e| e.is_validated_permitted_survivor())
            .map(|e| e.meta.owner.relay_association_id());
        let relay = owners.next()??;
        owners.all(|owner| owner == Some(relay)).then_some(relay)
    }

    fn can_still_make_progress(&self) -> bool {
        self.awaiting_network()
            || self.routes.values().any(|entry| {
                entry.is_healthy_survivor()
                    || (Some(entry.meta.path_id) == self.active_primary
                        && !entry.primary_in_doubt())
                    || (entry.is_validated_permitted_survivor()
                        && entry.needs_fresh_validation
                        && entry.meta.liveness.probe_waiting_ack)
            })
    }

    fn has_any_validated_permitted_survivor(&self) -> bool {
        self.routes
            .values()
            .any(ClientPathEntry::is_validated_permitted_survivor)
    }

    fn open_path_count(&self) -> usize {
        self.routes
            .values()
            .filter(|r| !r.meta.is_retiring_or_retired())
            .count()
    }

    fn handle_open_route(
        &mut self,
        network: &watch::Receiver<NetworkState>,
        route: RouteDescriptor,
        promote_on_ready: bool,
        allow_consuming_spare: bool,
        punch: Option<PendingPunch>,
    ) -> Result<(RouteId, PathId), MultipathError> {
        // A network retry cannot revive a policy cut or an old relay lease.
        if let Some(need) = &self.fresh_recovery {
            return Err(MultipathError::ConnectionFenced(need.clone()));
        }
        if let Some(StaleRelayGeneration {
            association_id,
            offered,
            minimum,
        }) = self.policy.stale_relay_minimum(route.owner)
        {
            return Err(MultipathError::StaleRelayGeneration {
                association_id,
                offered,
                minimum,
            });
        }
        if !self.policy.is_permitted(route.owner) {
            return Err(MultipathError::PolicyDenied(route.owner));
        }
        if !self.network_is_current(network) {
            return Err(MultipathError::NetworkChanged);
        }
        if punch
            .as_ref()
            .is_some_and(|guard| !(guard.live)() || !self.has_any_validated_permitted_survivor())
        {
            return Err(MultipathError::PolicyDenied(route.owner));
        }

        let capacity = self
            .conn
            .multipath_capacity()
            .ok_or(MultipathError::MultipathNotNegotiated)?;

        // A speculative path (including a punch or standby reproof) must
        // leave credit for recovery even during temporary ACK silence.
        let protect_survivor =
            !allow_consuming_spare && self.has_any_validated_permitted_survivor();
        if protect_survivor
            && self.config.reserved_spare_paths > 0
            && capacity.usable_replacement_paths <= self.config.reserved_spare_paths
        {
            return Err(MultipathError::ReservedSpareProtected {
                reserved_spare_paths: self.config.reserved_spare_paths,
                capacity,
            });
        }

        // Open the path BEFORE superseding any working older relay generation so a failed
        // `open_path` (e.g. NoReplacementCredit) NEVER disrupts or fences a working survivor.
        let open_attempt = self.conn.open_path(route.tuple, PathStatus::Backup);
        let Some(path_id) = open_attempt.path_id() else {
            let capacity = self
                .conn
                .multipath_capacity()
                .ok_or(MultipathError::MultipathNotNegotiated)?;
            let err = if capacity.remaining_path_ids == 0 {
                PathError::MaxPathIdReached
            } else if !capacity.next_path_has_remote_cid {
                PathError::RemoteCidsExhausted
            } else {
                PathError::ValidationFailed
            };

            if !protect_survivor && !self.can_still_make_progress() {
                let need = self.fence_connection(
                    FreshRecoveryReason::AllRoutesLostNoCredit {
                        last_open_error: Some(err),
                    },
                    true,
                    b"no replacement credit",
                );
                return Err(MultipathError::ConnectionFenced(need));
            }
            return Err(MultipathError::NoReplacementCredit {
                error: err,
                capacity,
            });
        };

        // Drop `OpenPath` future safely: `noq` keeps the path opening and delivers
        // `PathEvent::Established` / `PathEvent::Abandoned` via `self.path_events`.
        drop(open_attempt);

        let now = Instant::now();
        let route_id = self.alloc_route_id();
        let entry = ClientPathEntry {
            meta: RouteMeta {
                route_id,
                path_id,
                owner: route.owner,
                tuple: route.tuple,
                preference: route.preference,
                role: PathRole::Validating,
                local_validated: false,
                remote_validated: false,
                local_status: PathStatus::Backup,
                remote_status: None,
                permitted: true,
                superseded: false,
                dead: false,
                liveness: PathLiveness::new(now, None),
            },
            promote_on_ready,
            punch,
            opened_at: now,
            standby_response: None,
            needs_fresh_validation: false,
            validation_waiters: Vec::new(),
            revalidation: None,
        };
        self.routes.insert(path_id, entry);
        self.route_to_path.insert(route_id, path_id);
        // Record the spent credit immediately so the next replenishment
        // wakes a viewer even if it arrives before the next tick.
        self.last_capacity = self.conn.multipath_capacity();
        self.prune_retired_routes();

        // Cancel only *other unvalidated* older-generation candidates for the same relay
        // association immediately; keep any already-validated older generation alive until
        // this new generation completes both-ends validation!
        if let RouteOwner::Relay {
            association_id,
            generation,
        } = route.owner
        {
            self.supersede_unvalidated_older_relay_generations(association_id, generation, path_id);
        }

        let _ = self.event_tx.send(MultipathEvent::PathOpened {
            route_id,
            path_id,
            owner: route.owner,
        });

        Ok((route_id, path_id))
    }

    fn handle_wait_validated(
        &mut self,
        route_id: RouteId,
        reply: oneshot::Sender<Result<PathId, MultipathError>>,
    ) {
        let Some(&path_id) = self.route_to_path.get(&route_id) else {
            let _ = reply.send(Err(MultipathError::UnknownRoute(route_id.to_string())));
            return;
        };
        let Some(entry) = self.routes.get_mut(&path_id) else {
            let _ = reply.send(Err(MultipathError::UnknownRoute(route_id.to_string())));
            return;
        };
        if entry.meta.superseded {
            let _ = reply.send(Err(MultipathError::Superseded { route_id, path_id }));
            return;
        }
        if !entry.meta.permitted {
            let _ = reply.send(Err(MultipathError::PolicyDenied(entry.meta.owner)));
            return;
        }
        if entry.meta.dead || entry.meta.is_retiring_or_retired() {
            let _ = reply.send(Err(MultipathError::ValidationFailed {
                path_id,
                reason: "path was closed or abandoned before both endpoints validated".into(),
            }));
            return;
        }
        if entry.is_both_ends_validated() {
            let _ = reply.send(Ok(path_id));
            return;
        }
        entry.validation_waiters.push(reply);
    }

    fn handle_cancel_validation(&mut self, route_id: RouteId) -> Result<(), MultipathError> {
        let Some(&path_id) = self.route_to_path.get(&route_id) else {
            return Err(MultipathError::UnknownRoute(route_id.to_string()));
        };
        let Some(entry) = self.routes.get_mut(&path_id) else {
            return Err(MultipathError::UnknownRoute(route_id.to_string()));
        };
        if entry.is_validated_permitted_survivor() {
            return Err(MultipathError::RefusedToAbandonSurvivor { path_id });
        }
        entry.meta.superseded = true;
        entry.promote_on_ready = false;
        entry.resolve_validation_waiters(Err(MultipathError::Superseded { route_id, path_id }));
        if let Some(path) = self.conn.path(path_id) {
            let _ = path.cancel_probe();
        }
        let _ = self.try_close_path(path_id, RetireReason::Superseded);
        Ok(())
    }

    fn handle_promote_route(&mut self, route_id: RouteId) -> Result<PathId, MultipathError> {
        if let Some(ref need) = self.fresh_recovery {
            return Err(MultipathError::ConnectionFenced(need.clone()));
        }
        let Some(&path_id) = self.route_to_path.get(&route_id) else {
            return Err(MultipathError::UnknownRoute(route_id.to_string()));
        };
        let Some(entry) = self.routes.get(&path_id) else {
            return Err(MultipathError::UnknownRoute(route_id.to_string()));
        };
        if entry.meta.superseded {
            return Err(MultipathError::Superseded { route_id, path_id });
        }
        if !entry.meta.permitted {
            return Err(MultipathError::PolicyDenied(entry.meta.owner));
        }
        if !entry.is_both_ends_validated() {
            return Err(MultipathError::ValidationFailed {
                path_id,
                reason: "path has not been validated at both client and server".into(),
            });
        }
        if entry.meta.dead || entry.meta.is_retiring_or_retired() {
            return Err(MultipathError::ValidationFailed {
                path_id,
                reason: "path is dead or retiring".into(),
            });
        }

        if self.awaiting_network() || entry.needs_fresh_validation {
            return Err(MultipathError::ValidationFailed {
                path_id,
                reason: "path needs fresh validation".into(),
            });
        }
        self.promote_path(path_id, PromotionReason::ExplicitSwitch);
        Ok(path_id)
    }

    // Dropping a caller after enqueue closes only its reply channel.
    // Discard a switch once no caller still wants it, including before
    // another network can join a previous network's proof.
    fn discard_abandoned_switch(&mut self, path_id: PathId) {
        let Some(entry) = self.routes.get_mut(&path_id) else {
            return;
        };
        if let Some(pending) = &mut entry.revalidation {
            pending.waiters.retain(|reply| !reply.is_closed());
            if pending.waiters.is_empty() {
                if let Some(path) = self.conn.path(path_id) {
                    let _ = path.cancel_probe();
                }
                if entry.meta.role == PathRole::Revalidating {
                    entry.meta.role = pending.previous_role;
                }
                entry.revalidation = None;
            }
        }
    }

    fn handle_revalidate_and_switch_back(
        &mut self,
        route_id: RouteId,
        reply: oneshot::Sender<Result<PathId, MultipathError>>,
    ) {
        if let Some(ref need) = self.fresh_recovery {
            let _ = reply.send(Err(MultipathError::ConnectionFenced(need.clone())));
            return;
        }
        let Some(&path_id) = self.route_to_path.get(&route_id) else {
            let _ = reply.send(Err(MultipathError::UnknownRoute(route_id.to_string())));
            return;
        };
        if reply.is_closed() {
            return;
        }
        if self.awaiting_network() {
            let _ = reply.send(Err(MultipathError::ValidationFailed {
                path_id,
                reason: "waiting for the new network".into(),
            }));
            return;
        }
        self.discard_abandoned_switch(path_id);
        let Some(entry) = self.routes.get(&path_id) else {
            let _ = reply.send(Err(MultipathError::UnknownRoute(route_id.to_string())));
            return;
        };
        if entry.meta.superseded {
            let _ = reply.send(Err(MultipathError::Superseded { route_id, path_id }));
            return;
        }
        if !entry.meta.permitted {
            let _ = reply.send(Err(MultipathError::PolicyDenied(entry.meta.owner)));
            return;
        }
        if entry.meta.is_retiring_or_retired() {
            let _ = reply.send(Err(MultipathError::ValidationFailed {
                path_id,
                reason: "cannot switch back to a retired path".into(),
            }));
            return;
        }

        let Some(path) = self.conn.path(path_id) else {
            let _ = reply.send(Err(MultipathError::ValidationFailed {
                path_id,
                reason: "path handle no longer exists".into(),
            }));
            return;
        };
        let baseline_responses = path.progress().map_or(0, |p| p.on_path_responses);
        if path.probe().is_err() {
            let _ = reply.send(Err(MultipathError::ValidationFailed {
                path_id,
                reason: "failed to queue on-path PATH_CHALLENGE probe".into(),
            }));
            return;
        }

        let now = Instant::now();
        if let Some(entry) = self.routes.get_mut(&path_id) {
            let previous_role = entry.meta.role;
            entry.meta.role = PathRole::Revalidating;
            match entry.revalidation.as_mut() {
                Some(existing) => existing.waiters.push(reply),
                None => {
                    entry.revalidation = Some(PendingRevalidation {
                        previous_role,
                        baseline_responses,
                        started_at: now,
                        waiters: vec![reply],
                    });
                }
            }
        }
    }

    fn awaiting_network(&self) -> bool {
        self.network.borrow().change != self.resumed
    }

    fn network_is_current(&self, network: &watch::Receiver<NetworkState>) -> bool {
        let request = network.borrow();
        !request.has_changed() && !request.paused && request.change == self.resumed
    }

    fn resume_network(
        &mut self,
        generation: u64,
        local: Option<&[IpAddr]>,
    ) -> Result<NetworkResume, MultipathError> {
        if let Some(need) = &self.fresh_recovery {
            return Err(MultipathError::ConnectionFenced(need.clone()));
        }
        let state = *self.network.borrow();
        if state.paused || state.change != Some(generation) {
            return Ok(NetworkResume::Superseded);
        }
        if self.resumed == state.change {
            return Ok(NetworkResume::Applied);
        }
        self.resumed = state.change;
        // Also discard probes begun while the route lookup was in flight.
        self.invalidate_network();
        // Capture the previous source before noq clears it. A virtual relay
        // address says nothing about whether its underlying socket survived.
        self.source_lost_primary = self.active_primary.filter(|&id| {
            let Some(entry) = self.routes.get(&id) else {
                return false;
            };
            let source = self
                .conn
                .path(id)
                .and_then(|p| p.local_ip().ok().flatten())
                .or(entry.meta.tuple.local_ip());
            entry.meta.owner.is_direct()
                && source.zip(local).is_some_and(|(ip, addresses)| {
                    !ip.is_unspecified()
                        && !addresses
                            .iter()
                            .any(|a| a.to_canonical() == ip.to_canonical())
                })
        });
        self.conn.handle_network_change(&RecoverInPlace);
        if let Some(id) = self.active_primary {
            self.handle_mark_path_doubtful(id)?;
        } else {
            self.probe_validated_standbys(Instant::now(), None);
        }
        Ok(NetworkResume::Applied)
    }

    fn cancel_pending_validations(&mut self) {
        let pending: Vec<_> = self
            .routes
            .values()
            .filter(|r| r.meta.role == PathRole::Validating)
            .map(|r| r.meta.route_id)
            .collect();
        for route in pending {
            let _ = self.handle_cancel_validation(route);
        }
    }

    fn invalidate_network(&mut self) {
        self.source_lost_primary = None;
        self.local_switch_pending_since = None;
        let now = Instant::now();
        for entry in self
            .routes
            .values_mut()
            .filter(|e| e.is_validated_permitted_survivor() || e.revalidation.is_some())
        {
            // Never accept a delayed pre-roam PATH_RESPONSE as fresh proof.
            if let Some(path) = self.conn.path(entry.meta.path_id) {
                let _ = path.cancel_probe();
            }
            if let Some(pending) = &entry.revalidation {
                entry.meta.role = pending.previous_role;
                entry.resolve_revalidation_waiters(Err(MultipathError::ValidationFailed {
                    path_id: entry.meta.path_id,
                    reason: "network changed during path validation".into(),
                }));
            }
            entry.standby_response = None;
            entry.needs_fresh_validation = Some(entry.meta.path_id) != self.active_primary;
            entry
                .meta
                .liveness
                .invalidate_proof(entry.needs_fresh_validation.then_some(now));
        }
    }

    fn handle_mark_path_doubtful(&mut self, path_id: PathId) -> Result<(), MultipathError> {
        let now = Instant::now();
        if !self.routes.contains_key(&path_id) {
            return Err(MultipathError::UnknownRoute(path_id.to_string()));
        }

        // Probe the doubtful path itself and every validated permitted survivor together.
        let baseline = self.conn.path_progress(path_id);
        if let Some(path) = self.conn.path(path_id) {
            let _ = path.probe();
            let _ = path.ping();
        }
        if let Some(entry) = self.routes.get_mut(&path_id) {
            entry.meta.liveness.begin_probe(now, baseline, true);
            entry.meta.liveness.organic_doubt_probed = true;
        }
        self.probe_validated_standbys(now, Some(path_id));
        Ok(())
    }

    /// Probes every validated permitted non-primary survivor via on-path `PATH_CHALLENGE`
    /// so standby health is verified before failover (Spec #1168: "When a path looks
    /// doubtful validate survivors and prepare alternatives together").
    fn probe_validated_standbys(&mut self, now: Instant, exclude: Option<PathId>) {
        let standbys: Vec<PathId> = self
            .routes
            .values()
            .filter(|e| {
                Some(e.meta.path_id) != exclude
                    && Some(e.meta.path_id) != self.active_primary
                    && e.can_probe_standby()
            })
            .map(|e| e.meta.path_id)
            .collect();

        for target in standbys {
            self.probe_standby(target, now);
        }
    }

    fn probe_standby(&mut self, target: PathId, now: Instant) {
        let baseline = self.conn.path_progress(target);
        if let Some(path) = self.conn.path(target)
            && path.probe().is_ok()
            && let Some(entry) = self.routes.get_mut(&target)
        {
            entry.meta.liveness.begin_probe(now, baseline, false);
        }
    }

    fn handle_retire_dead_route(
        &mut self,
        route_id: RouteId,
        reason: RetireReason,
    ) -> Result<(), MultipathError> {
        let Some(&path_id) = self.route_to_path.get(&route_id) else {
            return Err(MultipathError::UnknownRoute(route_id.to_string()));
        };
        let Some(entry) = self.routes.get(&path_id) else {
            return Err(MultipathError::UnknownRoute(route_id.to_string()));
        };

        // Invariant: NEVER abandon a healthy validated permitted survivor to free IDs.
        if entry.is_healthy_survivor()
            && !matches!(reason, RetireReason::PolicyCut | RetireReason::Superseded)
        {
            return Err(MultipathError::RefusedToAbandonSurvivor { path_id });
        }

        self.try_close_path(path_id, reason)
    }

    fn reclaim_dead_routes(&mut self) -> Vec<PathId> {
        let candidates: Vec<(PathId, RetireReason)> = self
            .routes
            .values()
            .filter(|e| {
                !e.meta.is_retiring_or_retired()
                    && Some(e.meta.path_id) != self.active_primary
                    && !e.is_healthy_survivor()
                    && (e.meta.dead
                        || e.meta.superseded
                        || !e.meta.permitted
                        || e.meta.role == PathRole::Suspect)
            })
            .map(|e| {
                let reason = if !e.meta.permitted {
                    RetireReason::PolicyCut
                } else if e.meta.superseded {
                    RetireReason::Superseded
                } else {
                    RetireReason::DeadRoute
                };
                (e.meta.path_id, reason)
            })
            .collect();

        let mut retired = Vec::new();
        for (pid, reason) in candidates {
            if self.try_close_path(pid, reason).is_ok() {
                retired.push(pid);
            }
        }
        retired
    }

    fn try_close_path(
        &mut self,
        path_id: PathId,
        reason: RetireReason,
    ) -> Result<(), MultipathError> {
        if self.open_path_count() <= 1 {
            return Err(MultipathError::last_open_path(path_id));
        }
        let Some(path) = self.conn.path(path_id) else {
            return Ok(());
        };
        let _ = path.cancel_probe();
        if path.close().is_ok()
            && let Some(entry) = self.routes.get_mut(&path_id)
        {
            entry.meta.role = PathRole::Retiring;
            entry.meta.dead = true;
            entry.meta.local_status = PathStatus::Backup;
            entry.resolve_validation_waiters(Err(MultipathError::ValidationFailed {
                path_id,
                reason: format!("path retired ({reason:?})"),
            }));
            entry.resolve_revalidation_waiters(Err(MultipathError::ValidationFailed {
                path_id,
                reason: format!("path retired ({reason:?})"),
            }));
            self.retirements += 1;
            let _ = self.event_tx.send(MultipathEvent::PathRetired {
                path_id,
                owner: entry.meta.owner,
                reason,
            });
        }
        Ok(())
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
        let Some(entry) = self.routes.get_mut(&id) else {
            return;
        };

        if entry.meta.is_stale_or_blocked_for_late_event() {
            let owner = entry.meta.owner;
            self.ignored_late_validations += 1;
            let _ = self
                .event_tx
                .send(MultipathEvent::LateValidationIgnored { path_id: id, owner });
            let _ = self.try_close_path(id, RetireReason::LateValidation);
            return;
        }

        entry.meta.local_validated = true;
        entry
            .meta
            .liveness
            .reset_healthy(now, self.conn.path_progress(id));

        // Never promote before `remote_validated == true`! Even for emergency replacements,
        // wait until the server validates, policy-checks, and transmits its `PATH_STATUS_*`
        // confirmation (which rides directly over validated `id` even when prior routes are dead).
        if entry.is_both_ends_validated() {
            self.complete_both_ends_validation(id);
        }
    }

    fn on_remote_status(&mut self, id: PathId, status: PathStatus) {
        let now = Instant::now();
        let Some(entry) = self.routes.get_mut(&id) else {
            return;
        };

        if entry.meta.is_stale_or_blocked_for_late_event() {
            let owner = entry.meta.owner;
            self.ignored_late_validations += 1;
            let _ = self
                .event_tx
                .send(MultipathEvent::LateValidationIgnored { path_id: id, owner });
            let _ = self.try_close_path(id, RetireReason::LateValidation);
            return;
        }

        let was_both_ready = entry.is_both_ends_validated();
        entry.meta.remote_status = Some(status);
        entry.meta.remote_validated = true;
        entry.meta.liveness.last_progress_at = now;

        if !was_both_ready && entry.is_both_ends_validated() {
            self.complete_both_ends_validation(id);
            return;
        }

        if !entry.accepts_peer_promotion() || self.awaiting_network() {
            return;
        }

        // The peer can still be announcing the old primary when our
        // on-path proof arrives. Let it mirror the switch before accepting
        // another demotion. Silence, abandonment and policy cuts still
        // act independently, even if the peer never confirms our choice.
        if self.active_primary == Some(id) && status == PathStatus::Available {
            self.local_switch_pending_since = None;
        } else if self.awaiting_peer_confirmation(now) {
            return;
        }

        match status {
            PathStatus::Available => {
                // A single outstanding ACK on the primary is ordinary
                // traffic. Wait for demotion or actual doubt before
                // treating a second Available as a request to switch.
                if self.active_primary != Some(id) {
                    let active_demoted_or_unhealthy = self.active_primary.is_none_or(|pid| {
                        self.routes.get(&pid).is_none_or(|p| {
                            p.meta.remote_status == Some(PathStatus::Backup) || p.primary_in_doubt()
                        })
                    });
                    if active_demoted_or_unhealthy {
                        self.promote_path(id, PromotionReason::PeerStatusCoordination);
                    }
                }
            }
            PathStatus::Backup => {
                // Server demoted our active primary (e.g. `Available(new)` arrived BEFORE
                // `Backup(old)`). Immediately switch to the validated permitted path the
                // server marked Available!
                if self.active_primary == Some(id)
                    && let Some(target) = self.best_remote_available_survivor(Some(id))
                {
                    self.promote_path(target, PromotionReason::PeerStatusCoordination);
                }
            }
        }
    }

    fn awaiting_peer_confirmation(&self, now: Instant) -> bool {
        self.local_switch_pending_since.is_some_and(|since| {
            now.saturating_duration_since(since) < self.config.timings.suspect_silence_timeout
        })
    }

    fn complete_both_ends_validation(&mut self, id: PathId) {
        if self.awaiting_network()
            && let Some(entry) = self.routes.get_mut(&id)
        {
            // The final event raced the change notification. Do not
            // transfer a pre-change validation into the new network.
            entry.meta.remote_validated = false;
            let route = entry.meta.route_id;
            let _ = self.handle_cancel_validation(route);
            return;
        }
        if let Some(entry) = self.routes.get_mut(&id)
            && let Some(guard) = entry.punch.take()
        {
            if !(guard.live)() {
                // The last validation event raced a cancellation. Never make
                // this candidate a survivor, even for automatic failover.
                entry.meta.remote_validated = false;
                let route = entry.meta.route_id;
                let _ = self.handle_cancel_validation(route);
                return;
            }
            // Publish proof here. Promoting the path wakes the traversal
            // task and can cancel its wait for the command reply.
            (guard.validated)();
        }
        let (route_id, owner, promote_on_ready) = {
            let Some(entry) = self.routes.get_mut(&id) else {
                return;
            };
            if entry.meta.role == PathRole::Validating {
                entry.meta.role = PathRole::Standby;
            }
            (
                entry.meta.route_id,
                entry.meta.owner,
                entry.promote_on_ready,
            )
        };

        let _ = self.event_tx.send(MultipathEvent::PathValidatedBothEnds {
            route_id,
            path_id: id,
            owner,
        });

        // If this is a newer relay generation, advance policy monotonically now that the
        // replacement is validated at BOTH endpoints, promote `id` BEFORE retiring any
        // active older generation, and retire all older generations cleanly!
        let mut superseded_older = Vec::new();
        let mut older_was_primary = false;
        if let RouteOwner::Relay {
            association_id,
            generation,
        } = owner
        {
            self.policy
                .advance_relay_generation(association_id, generation);
            for e in self.routes.values_mut() {
                if e.meta.path_id != id
                    && !e.meta.is_retiring_or_retired()
                    && matches!(
                        e.meta.owner,
                        RouteOwner::Relay {
                            association_id: assoc,
                            generation: old_gen,
                        } if assoc == association_id && old_gen < generation
                    )
                {
                    e.meta.superseded = true;
                    e.meta.permitted = false;
                    e.promote_on_ready = false;
                    if self.active_primary == Some(e.meta.path_id) {
                        older_was_primary = true;
                    }
                    superseded_older.push(e.meta.path_id);
                }
            }
        }

        let remote_is_available = self
            .routes
            .get(&id)
            .is_some_and(|e| e.meta.remote_status == Some(PathStatus::Available));
        let should_promote = promote_on_ready
            || older_was_primary
            || self.active_primary.is_none()
            || (remote_is_available
                && self.active_primary.is_some_and(|pid| {
                    self.routes
                        .get(&pid)
                        .is_none_or(|p| !p.is_healthy_survivor())
                }));

        if should_promote && self.active_primary != Some(id) {
            let reason = if older_was_primary {
                PromotionReason::PolicyCutFailover
            } else if self.active_primary.is_none_or(|pid| {
                self.routes
                    .get(&pid)
                    .is_none_or(|p| !p.is_healthy_survivor())
            }) {
                PromotionReason::EmergencyReplacement
            } else {
                PromotionReason::ExplicitSwitch
            };
            self.promote_path(id, reason);
        }

        // A woken traversal task must see the new primary before it
        // decides whether another relay upgrade is warranted.
        self.publish_status(false);
        if let Some(entry) = self.routes.get_mut(&id) {
            entry.resolve_validation_waiters(Ok(id));
        }

        for old_pid in superseded_older {
            let _ = self.try_close_path(old_pid, RetireReason::Superseded);
        }
    }

    fn on_path_abandoned(&mut self, id: PathId) {
        let mut was_validating = false;
        let owner = if let Some(entry) = self.routes.get_mut(&id) {
            let already_retiring = entry.meta.is_retiring_or_retired();
            was_validating = entry.meta.role == PathRole::Validating;
            entry.meta.role = PathRole::Retiring;
            entry.meta.dead = true;
            entry.meta.local_status = PathStatus::Backup;
            entry.resolve_validation_waiters(Err(MultipathError::ValidationFailed {
                path_id: id,
                reason: "path abandoned".into(),
            }));
            entry.resolve_revalidation_waiters(Err(MultipathError::ValidationFailed {
                path_id: id,
                reason: "path abandoned".into(),
            }));
            (!already_retiring).then_some(entry.meta.owner)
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
            self.local_switch_pending_since = None;
            if !self.awaiting_network()
                && let Some(survivor) = self.best_healthy_survivor(Some(id))
            {
                self.promote_path(survivor, PromotionReason::PeerStatusCoordination);
            }
        }
        if was_validating {
            self.evaluate_total_loss(true);
        }
    }

    fn on_path_discarded(&mut self, id: PathId) {
        if let Some(entry) = self.routes.get_mut(&id) {
            entry.meta.role = PathRole::Retired;
            entry.meta.dead = true;
        }
        self.prune_retired_routes();
    }

    fn reconcile_after_lag(&mut self) {
        let tracked: Vec<PathId> = self.routes.keys().copied().collect();
        for pid in tracked {
            if let Some(progress) = self.conn.path_progress(pid) {
                if progress.abandoned {
                    self.on_path_abandoned(pid);
                } else {
                    if progress.validated
                        && self
                            .routes
                            .get(&pid)
                            .is_some_and(|e| !e.meta.local_validated)
                    {
                        self.on_path_established(pid);
                    }
                    if let Some(remote) = progress.remote_status
                        && self
                            .routes
                            .get(&pid)
                            .is_some_and(|e| e.meta.remote_status != Some(remote))
                    {
                        self.on_remote_status(pid, remote);
                    }
                }
            }
        }
    }

    fn on_tick(&mut self, confirmed: bool) {
        if self.fresh_recovery.is_some() {
            return;
        }

        let now = Instant::now();
        observe_credit_replenished(&self.conn, &mut self.last_capacity, &self.event_tx);

        let cancelled: Vec<_> = self
            .routes
            .values()
            .filter(|entry| {
                entry.meta.role == PathRole::Validating
                    && entry.punch.as_ref().is_some_and(|guard| !(guard.live)())
            })
            .map(|entry| entry.meta.route_id)
            .collect();
        for route in cancelled {
            let _ = self.handle_cancel_validation(route);
        }

        // 1. Expire timed-out candidate validations, cancel probes, and retire them so late
        //    completions are rejected and path-ID / peer-CID credit is replenished.
        let timed_out_validations: Vec<PathId> = self
            .routes
            .values()
            .filter(|e| {
                e.meta.role == PathRole::Validating
                    && !e.meta.superseded
                    && !e.is_both_ends_validated()
                    && now.saturating_duration_since(e.opened_at)
                        >= self.config.timings.validation_timeout
            })
            .map(|e| e.meta.path_id)
            .collect();

        let validation_timed_out = !timed_out_validations.is_empty();
        for pid in timed_out_validations {
            if let Some(entry) = self.routes.get_mut(&pid) {
                entry.meta.superseded = true;
                entry.meta.dead = true;
                entry.promote_on_ready = false;
                entry.resolve_validation_waiters(Err(MultipathError::ValidationFailed {
                    path_id: pid,
                    reason: "timed out awaiting validation at both endpoints".into(),
                }));
            }
            if let Some(path) = self.conn.path(pid) {
                let _ = path.cancel_probe();
            }
            let _ = self.try_close_path(pid, RetireReason::ValidationTimedOut);
        }
        if validation_timed_out {
            self.evaluate_total_loss(true);
            if self.fresh_recovery.is_some() {
                return;
            }
        }

        if self.awaiting_network() {
            return;
        }

        // 2. Check active on-path revalidations (for switch-back). Cancel probe timers on
        //    expiry so `PathTimer::PathChallengeLost` and `unconfirmed_challenges` never leak!
        let revalidating: Vec<PathId> = self
            .routes
            .values()
            .filter(|e| e.revalidation.is_some())
            .map(|e| e.meta.path_id)
            .collect();

        for pid in revalidating {
            self.discard_abandoned_switch(pid);
            let progress = self.conn.path_progress(pid);
            let mut succeeded = false;
            let mut expired = false;
            if let Some(entry) = self.routes.get_mut(&pid)
                && let Some(reval) = entry.revalidation.as_ref()
            {
                if let Some(p) = progress
                    && !p.abandoned
                    && p.on_path_responses > reval.baseline_responses
                {
                    succeeded = true;
                } else if now.saturating_duration_since(reval.started_at)
                    >= self.config.timings.revalidation_timeout
                {
                    expired = true;
                }
            }

            if succeeded {
                if let Some(entry) = self.routes.get_mut(&pid) {
                    entry.meta.dead = false;
                    entry.needs_fresh_validation = false;
                    entry.meta.liveness.reset_healthy(now, progress);
                    entry.resolve_revalidation_waiters(Ok(pid));
                }
                self.promote_path(pid, PromotionReason::SwitchBackRevalidated);
            } else if expired {
                if let Some(path) = self.conn.path(pid) {
                    let _ = path.cancel_probe();
                }
                if let Some(entry) = self.routes.get_mut(&pid) {
                    entry.meta.role = PathRole::Suspect;
                    entry.resolve_revalidation_waiters(Err(MultipathError::ValidationFailed {
                        path_id: pid,
                        reason: "revalidation PATH_CHALLENGE received no on-path PATH_RESPONSE"
                            .into(),
                    }));
                }
            }
        }

        // 3. Refresh probe progress for all non-primary survivors (organic or manual doubt).
        let standby_ids: Vec<PathId> = self
            .routes
            .values()
            .filter(|e| {
                Some(e.meta.path_id) != self.active_primary
                    && e.is_validated_permitted_survivor()
                    && e.revalidation.is_none()
            })
            .map(|e| e.meta.path_id)
            .collect();
        let mut fresh_peer_choice = false;
        for pid in standby_ids {
            if let Some(p) = self.conn.path_progress(pid)
                && let Some(entry) = self.routes.get_mut(&pid)
            {
                if p.on_path_responses > entry.meta.liveness.last_on_path_responses {
                    fresh_peer_choice |= entry.needs_fresh_validation
                        && entry.meta.remote_status == Some(PathStatus::Available);
                    entry.meta.liveness.last_largest_acked = p.largest_acked_packet;
                    entry.meta.liveness.last_on_path_responses = p.on_path_responses;
                    entry.meta.liveness.last_progress_at = now;
                    entry.meta.liveness.suspect_since = None;
                    if entry.meta.liveness.probe_waiting_ack {
                        // Date evidence by the challenge. A delayed response
                        // to a pre-change probe cannot extend a new check.
                        entry.standby_response = Some(entry.meta.liveness.last_probe_sent_at);
                    }
                    entry.meta.liveness.probe_waiting_ack = false;
                    entry.meta.liveness.probe_confirmed = true;
                    entry.needs_fresh_validation = false;
                    if entry.meta.role == PathRole::Suspect {
                        entry.meta.role = PathRole::Standby;
                    }
                } else if entry.meta.liveness.probe_waiting_ack
                    && now.saturating_duration_since(entry.meta.liveness.last_probe_sent_at)
                        >= self.config.timings.suspect_silence_timeout
                {
                    if let Some(path) = self.conn.path(pid) {
                        let _ = path.cancel_probe();
                    }
                    entry
                        .meta
                        .liveness
                        .suspect_since
                        .get_or_insert(entry.meta.liveness.last_probe_sent_at);
                    entry.meta.liveness.probe_waiting_ack = false;
                    entry.meta.liveness.probe_confirmed = false;
                    entry.meta.role = PathRole::Suspect;
                }
            }
        }

        if self.network.borrow().paused {
            return;
        }
        // A peer can send status on a different path. Honour a deferred
        // choice only after the selected route itself has answered.
        if fresh_peer_choice
            && !self.awaiting_peer_confirmation(now)
            && let Some(primary) = self.active_primary
            && self
                .routes
                .get(&primary)
                .is_some_and(|e| e.meta.remote_status == Some(PathStatus::Backup))
            && let Some(target) = self.best_remote_available_survivor(Some(primary))
        {
            self.promote_path(target, PromotionReason::PeerStatusCoordination);
            return;
        }
        // We can already send the first health request before HANDSHAKE_DONE.
        // Until then the server may still be receiving our authentication and
        // cannot yet supply replacement CIDs. Let the dial deadline bound that
        // wait instead of declaring total path loss after one slow round trip.
        if !confirmed {
            return;
        }
        // One client clock for both routes. Application traffic and the
        // individual ACKs must never shift one route onto a second wakeup.
        let idle_due = now.saturating_duration_since(self.last_idle_batch)
            >= self.config.timings.probe_interval;
        if idle_due {
            self.last_idle_batch = now;
            for entry in self.routes.values_mut() {
                if entry.meta.role == PathRole::Standby
                    && entry.meta.owner.is_relay()
                    && entry.is_validated_permitted_survivor()
                    && !entry.meta.liveness.probe_waiting_ack
                    && let Some(path) = self.conn.path(entry.meta.path_id)
                {
                    let baseline = self.conn.path_progress(entry.meta.path_id);
                    if path.probe().is_ok() {
                        entry.meta.liveness.begin_probe(now, baseline, false);
                    }
                }
            }
        }

        // 4. Measure transport progress on active primary independently of agent output.
        let Some(primary_id) = self.active_primary else {
            // A listener cut can abandon several direct paths together.
            // The first choice may already be closed in QUIC, or the
            // relay's challenge may finish after the abandon event.
            if let Some(survivor) = self.best_healthy_survivor(None) {
                self.promote_path(survivor, PromotionReason::PeerStatusCoordination);
            } else {
                self.evaluate_total_loss(false);
            }
            return;
        };
        let Some(progress) = self.conn.path_progress(primary_id) else {
            return;
        };
        if progress.abandoned {
            self.on_path_abandoned(primary_id);
            self.evaluate_total_loss(false);
            return;
        }

        let sample = match self.routes.get_mut(&primary_id) {
            Some(entry) => {
                let s = entry.meta.liveness.sample_primary(
                    &self.conn,
                    primary_id,
                    progress,
                    now,
                    &self.config.timings,
                    idle_due,
                );
                if s.silence_elapsed.is_none() && entry.meta.liveness.suspect_since.is_none() {
                    entry.meta.dead = false;
                    self.source_lost_primary = None;
                }
                s
            }
            None => return,
        };

        if self.source_lost_primary == Some(primary_id)
            && let Some(id) = self.best_healthy_survivor(Some(primary_id))
            && self.routes[&id].meta.liveness.probe_confirmed
        {
            self.promote_path(id, PromotionReason::SourceAddressLost);
            return;
        }

        // Organic suspect-path probing: as soon as the active primary enters doubt,
        // validate all surviving standbys via on-path PATH_CHALLENGE immediately!
        if sample.newly_doubtful {
            self.probe_validated_standbys(now, Some(primary_id));
        }

        if let Some(elapsed) = sample.silence_elapsed {
            let _ = self.event_tx.send(MultipathEvent::PathSuspectSilent {
                path_id: primary_id,
                elapsed,
            });
            if let Some(entry) = self.routes.get_mut(&primary_id) {
                entry.meta.role = PathRole::Suspect;
            }

            if let Some(survivor) = self.best_healthy_survivor(Some(primary_id)) {
                self.promote_path(survivor, PromotionReason::SuspectPrimarySilence);
            } else {
                self.evaluate_total_loss(false);
            }
        }
    }

    fn evaluate_total_loss(&mut self, due_to_validation_failure: bool) {
        if self.fresh_recovery.is_some() || self.can_still_make_progress() {
            return;
        }
        let has_validating = self
            .routes
            .values()
            .any(|e| e.meta.role == PathRole::Validating && !e.meta.superseded && e.meta.permitted);
        if has_validating {
            return;
        }
        let capacity = self.conn.multipath_capacity();
        let has_usable_spare = capacity.is_some_and(|c| c.usable_replacement_paths > 0);
        if !has_usable_spare {
            let reason = if due_to_validation_failure {
                FreshRecoveryReason::AllRoutesLostValidationFailed
            } else {
                let last_open_error = capacity.map(|c| {
                    if c.remaining_path_ids == 0 {
                        PathError::MaxPathIdReached
                    } else {
                        PathError::RemoteCidsExhausted
                    }
                });
                FreshRecoveryReason::AllRoutesLostNoCredit { last_open_error }
            };
            let _ = self.fence_connection(reason, true, b"all routes lost");
        }
    }

    fn promote_path(&mut self, target_id: PathId, reason: PromotionReason) {
        let Some(target_path) = self.conn.path(target_id) else {
            return;
        };
        let old_primary = self.active_primary;
        let now = Instant::now();

        if target_path.announce_status(PathStatus::Available).is_err() {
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
                && !other_entry.meta.is_retiring_or_retired()
            {
                if let Some(other_path) = self.conn.path(other_id) {
                    let _ = if Some(other_id) == old_primary {
                        other_path.announce_status(PathStatus::Backup)
                    } else {
                        other_path.set_status(PathStatus::Backup)
                    };
                }
                other_entry.meta.local_status = PathStatus::Backup;
                if Some(other_id) == old_primary {
                    // Primary PINGs expect an ACK. A standby waits for a
                    // PATH_RESPONSE instead, so let it issue its own challenge.
                    other_entry.meta.liveness.probe_waiting_ack = false;
                    if other_entry.meta.role == PathRole::Primary {
                        other_entry.meta.role = PathRole::Standby;
                    }
                    if let Some(path) = self.conn.path(other_id) {
                        let _ = path.cancel_probe();
                    }
                    // Require fresh on-path validation before showing the
                    // demoted old primary as a ready backup (`#1279`).
                    other_entry.needs_fresh_validation = true;
                    other_entry.standby_response = None;
                    if let Some(progress) = self.conn.path_progress(other_id) {
                        other_entry.meta.liveness.last_on_path_responses =
                            progress.on_path_responses;
                    }
                }
            }
        }

        let owner = if let Some(entry) = self.routes.get_mut(&target_id) {
            entry.meta.local_status = PathStatus::Available;
            entry.meta.role = PathRole::Primary;
            entry.promote_on_ready = false;
            entry.meta.dead = false;
            entry.needs_fresh_validation = false;
            entry
                .meta
                .liveness
                .reset_healthy(now, self.conn.path_progress(target_id));
            entry.meta.owner
        } else {
            return;
        };

        self.active_primary = Some(target_id);
        self.source_lost_primary = None;
        // Check a retained relay at handoff. Otherwise an outstanding ACK
        // at demotion can hide the backup until the next idle batch.
        if owner.is_direct()
            && !self.network.borrow().paused
            && !self.awaiting_network()
            && let Some(old) = old_primary
            && self
                .routes
                .get(&old)
                .is_some_and(|r| r.meta.owner.is_relay() && r.can_probe_standby())
        {
            self.probe_standby(old, now);
        }
        // A relay can answer its challenge before our switch reaches the
        // peer. Its answer establishes only that the backup is ready.
        let local_switch = reason == PromotionReason::SwitchBackRevalidated
            || (owner.is_direct() && reason != PromotionReason::PeerStatusCoordination);
        self.local_switch_pending_since =
            (local_switch && old_primary.is_some_and(|old| old != target_id)).then_some(now);
        self.promotions += 1;
        shaman_pairing::traversal_event!(
            "client QUIC promoted path={target_id:?} owner={owner:?} reason={reason:?}"
        );
        let _ = self.event_tx.send(MultipathEvent::PathPromoted {
            from: old_primary,
            to: target_id,
            owner,
            reason,
        });
    }

    /// Chooses the best healthy validated permitted survivor, prioritizing survivors whose
    /// on-path doubt probe positively confirmed bidirectional liveness over unconfirmed ones.
    fn best_healthy_survivor(&self, exclude: Option<PathId>) -> Option<PathId> {
        self.routes
            .values()
            .filter(|e| Some(e.meta.path_id) != exclude && e.is_healthy_survivor())
            .max_by_key(|e| {
                (
                    e.meta.liveness.probe_confirmed,
                    !e.meta.liveness.probe_waiting_ack,
                    e.meta.preference,
                    e.meta.path_id,
                )
            })
            .map(|e| e.meta.path_id)
    }

    fn best_remote_available_survivor(&self, exclude: Option<PathId>) -> Option<PathId> {
        self.routes
            .values()
            .filter(|e| {
                Some(e.meta.path_id) != exclude
                    && e.accepts_peer_promotion()
                    && e.meta.remote_status == Some(PathStatus::Available)
            })
            .max_by_key(|e| (e.meta.preference, e.meta.path_id))
            .map(|e| e.meta.path_id)
    }

    /// Cancels only *unvalidated* older-generation validation attempts for `association_id`
    /// when a newer generation opens; already-validated older generations stay intact until
    /// the new generation finishes both-ends validation.
    fn supersede_unvalidated_older_relay_generations(
        &mut self,
        association_id: u64,
        new_generation: u64,
        keep_path: PathId,
    ) {
        let stale: Vec<PathId> = self
            .routes
            .values()
            .filter(|e| {
                e.meta.path_id != keep_path
                    && !e.meta.is_retiring_or_retired()
                    && !e.is_both_ends_validated()
                    && matches!(
                        e.meta.owner,
                        RouteOwner::Relay {
                            association_id: assoc,
                            generation,
                        } if assoc == association_id && generation < new_generation
                    )
            })
            .map(|e| e.meta.path_id)
            .collect();

        for pid in stale {
            if let Some(entry) = self.routes.get_mut(&pid) {
                entry.meta.superseded = true;
                entry.meta.permitted = false;
                entry.promote_on_ready = false;
                let route_id = entry.meta.route_id;
                entry.resolve_validation_waiters(Err(MultipathError::Superseded {
                    route_id,
                    path_id: pid,
                }));
            }
            if self.open_path_count() > 1 {
                let _ = self.try_close_path(pid, RetireReason::Superseded);
            }
        }
    }

    fn handle_policy_cut(&mut self, cut: PolicyCut) -> Result<PolicyCutOutcome, MultipathError> {
        let terminal = self.policy.apply_cut(cut);
        let mut revoked_paths = Vec::new();
        let mut surviving_paths = Vec::new();

        for entry in self.routes.values_mut() {
            if entry.meta.is_retiring_or_retired() {
                continue;
            }
            if terminal || !self.policy.is_permitted(entry.meta.owner) {
                entry.meta.permitted = false;
                entry.promote_on_ready = false;
                let owner = entry.meta.owner;
                entry.resolve_validation_waiters(Err(MultipathError::PolicyDenied(owner)));
                entry.resolve_revalidation_waiters(Err(MultipathError::PolicyDenied(owner)));
                revoked_paths.push(entry.meta.path_id);
            } else if entry.is_validated_permitted_survivor() {
                surviving_paths.push(entry.meta.path_id);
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

        if !self.has_any_validated_permitted_survivor() {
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

        if self
            .active_primary
            .is_none_or(|pid| revoked_paths.contains(&pid))
        {
            if self.awaiting_network() {
                // Withdraw permission now. The remaining routes keep their
                // ownership and will be challenged when traffic can resume.
                self.active_primary = None;
            } else if let Some(survivor) = self.best_healthy_survivor(None).or_else(|| {
                self.routes
                    .values()
                    .find(|e| e.is_validated_permitted_survivor())
                    .map(|e| e.meta.path_id)
            }) {
                self.promote_path(survivor, PromotionReason::PolicyCutFailover);
            }
        }

        for id in &revoked_paths {
            let _ = self.try_close_path(*id, RetireReason::PolicyCut);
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
        shaman_pairing::traversal_event!("client QUIC fenced {need:?}");
        self.active_primary = None;
        self.fresh_recovery = Some(need.clone());
        self.fail_all_waiters(MultipathError::ConnectionFenced(need.clone()));
        self.conn.close(1u32.into(), wire_reason);
        let _ = self
            .event_tx
            .send(MultipathEvent::FreshRecoveryRequired(need.clone()));
        need
    }

    fn fail_all_waiters(&mut self, err: MultipathError) {
        for entry in self.routes.values_mut() {
            entry.resolve_validation_waiters(Err(err.clone()));
            entry.resolve_revalidation_waiters(Err(err.clone()));
        }
    }

    fn prune_retired_routes(&mut self) {
        while self.routes.len() > self.config.max_managed_routes {
            let oldest_retired = self
                .routes
                .values()
                .filter(|e| e.meta.role == PathRole::Retired)
                .min_by_key(|e| e.meta.route_id)
                .map(|e| (e.meta.route_id, e.meta.path_id));
            let Some((rid, pid)) = oldest_retired else {
                break;
            };
            self.routes.remove(&pid);
            self.route_to_path.remove(&rid);
        }
    }

    fn build_snapshot(&self) -> MultipathSnapshot {
        build_multipath_snapshot(
            &self.conn,
            self.active_primary,
            self.routes.values().map(|e| &e.meta),
            &self.fresh_recovery,
            self.ignored_late_validations,
            self.promotions,
            self.retirements,
        )
    }
}

impl MultipathError {
    fn last_open_path(path_id: PathId) -> Self {
        Self::ValidationFailed {
            path_id,
            reason: "cannot close the last remaining open path".into(),
        }
    }
}
