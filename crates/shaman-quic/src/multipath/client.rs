//! Client-side QUIC multipath coordinator and replacement-path reservation engine
//! (#1186, Spec #1168 shipping condition 4).
//!
//! Responsibilities:
//! - Open all additional QUIC multipath paths exclusively from the client.
//! - Track both path-ID credit and matching peer connection-ID credit
//!   ([`MultipathCapacity`]), keeping a reserved spare beyond primary, standby, and
//!   validation in progress.
//! - Retire dead, failed, superseded, and revoked routes to replenish credit while a
//!   route works, and NEVER abandon a validated permitted survivor to free IDs.
//! - Require validation at both endpoints (local `PathEvent::Established` + server
//!   `PathEvent::RemoteStatus` confirmation) before promoting a candidate over a working
//!   primary, and coordinate both schedulers on promotion, failover, and switch-back.
//! - Measure transport liveness independently of application/agent output and promote a
//!   healthy replacement at `suspect_silence_timeout` (default 500 ms).
//! - Reject stale relay generations, cancelled/expired late validations, and revoked
//!   routes; produce an explicit [`FreshRecoveryNeed`] when no survivor remains and no
//!   replacement can be validated.

use std::{collections::HashMap, time::Instant};

use futures_util::StreamExt;
use noq::{Connection, FourTuple, MultipathCapacity, PathError, PathEvent, PathId, PathStatus};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::multipath::{
    config::MultipathConfig,
    model::{
        FreshRecoveryNeed, FreshRecoveryReason, ManagedRouteSnapshot, MultipathError,
        MultipathEvent, MultipathSnapshot, PathRole, PolicyCut, PolicyCutOutcome, PromotionReason,
        RetireReason, RouteDescriptor, RouteId, RouteOwner, RoutePolicy, RoutePreference,
    },
};

enum ClientCommand {
    OpenRoute {
        route: RouteDescriptor,
        promote_on_ready: bool,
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

/// Cloneable control handle for [`ClientMultipathDriver`].
#[derive(Clone)]
pub struct ClientMultipathHandle {
    cmd_tx: mpsc::Sender<ClientCommand>,
    event_tx: broadcast::Sender<MultipathEvent>,
}

impl ClientMultipathHandle {
    /// Opens a standby candidate path in [`PathStatus::Backup`] without disturbing the
    /// current primary path.
    pub async fn open_standby(
        &self,
        route: RouteDescriptor,
    ) -> Result<(RouteId, PathId), MultipathError> {
        self.open_route(route, false).await
    }

    /// Opens a replacement candidate path. If `promote_on_ready` is `true`, the coordinator
    /// automatically promotes it (and coordinates both schedulers) once validated at both ends.
    pub async fn open_replacement(
        &self,
        route: RouteDescriptor,
        promote_on_ready: bool,
    ) -> Result<(RouteId, PathId), MultipathError> {
        self.open_route(route, promote_on_ready).await
    }

    async fn open_route(
        &self,
        route: RouteDescriptor,
        promote_on_ready: bool,
    ) -> Result<(RouteId, PathId), MultipathError> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::OpenRoute {
                route,
                promote_on_ready,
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
    baseline_responses: u64,
    started_at: Instant,
    waiters: Vec<oneshot::Sender<Result<PathId, MultipathError>>>,
}

struct ClientPathEntry {
    route_id: RouteId,
    path_id: PathId,
    owner: RouteOwner,
    tuple: FourTuple,
    preference: RoutePreference,
    role: PathRole,
    promote_on_ready: bool,
    opened_at: Instant,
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
    validation_waiters: Vec<oneshot::Sender<Result<PathId, MultipathError>>>,
    revalidation: Option<PendingRevalidation>,
}

impl ClientPathEntry {
    fn is_both_ends_validated(&self) -> bool {
        self.local_validated && self.remote_validated
    }

    fn is_validated_permitted_survivor(&self) -> bool {
        self.is_both_ends_validated()
            && self.permitted
            && !self.superseded
            && !self.dead
            && !matches!(self.role, PathRole::Retiring | PathRole::Retired)
    }

    fn is_healthy_survivor(&self) -> bool {
        self.is_validated_permitted_survivor() && self.suspect_since.is_none()
    }

    fn resolve_validation_waiters(&mut self, result: Result<PathId, MultipathError>) {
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

/// Bounded driver task coordinating client-side multipath opening, validation,
/// scheduler coordination, silence failover, credit replenishment, and recovery fencing.
pub struct ClientMultipathDriver {
    conn: Connection,
    path_events: noq::PathEvents,
    config: MultipathConfig,
    policy: RoutePolicy,
    cmd_rx: mpsc::Receiver<ClientCommand>,
    event_tx: broadcast::Sender<MultipathEvent>,
    next_route_id: u64,
    active_primary: Option<PathId>,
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
                route_id: initial_route_id,
                path_id: PathId::ZERO,
                owner: initial_route.owner,
                tuple: initial_route.tuple,
                preference: initial_route.preference,
                role: PathRole::Primary,
                promote_on_ready: false,
                opened_at: now,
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
                validation_waiters: Vec::new(),
                revalidation: None,
            },
        );
        let mut route_to_path = HashMap::new();
        route_to_path.insert(initial_route_id, PathId::ZERO);

        let last_capacity = connection.multipath_capacity();
        let handle = ClientMultipathHandle {
            cmd_tx,
            event_tx: event_tx.clone(),
        };
        let driver = ClientMultipathDriver {
            conn: connection,
            path_events,
            config,
            policy,
            cmd_rx,
            event_tx,
            next_route_id: 2,
            active_primary: Some(PathId::ZERO),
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

        loop {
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

                cmd = self.cmd_rx.recv() => {
                    match cmd {
                        Some(ClientCommand::OpenRoute {
                            route,
                            promote_on_ready,
                            reply,
                        }) => {
                            let res = self.handle_open_route(route, promote_on_ready);
                            let _ = reply.send(res);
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

                _ = tick.tick() => {
                    self.on_tick();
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
            ClientCommand::MarkPathDoubtful { reply, .. } => {
                let _ = reply.send(Err(err));
            }
            ClientCommand::RetireDeadRoute { reply, .. } => {
                let _ = reply.send(Err(err));
            }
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

    fn active_owner(&self) -> Option<RouteOwner> {
        self.active_primary
            .and_then(|id| self.routes.get(&id))
            .map(|r| r.owner)
    }

    fn has_healthy_survivor(&self) -> bool {
        self.routes
            .values()
            .any(ClientPathEntry::is_healthy_survivor)
    }

    fn has_any_validated_permitted_survivor(&self) -> bool {
        self.routes
            .values()
            .any(ClientPathEntry::is_validated_permitted_survivor)
    }

    fn open_path_count(&self) -> usize {
        self.routes
            .values()
            .filter(|r| !matches!(r.role, PathRole::Retiring | PathRole::Retired))
            .count()
    }

    fn handle_open_route(
        &mut self,
        route: RouteDescriptor,
        promote_on_ready: bool,
    ) -> Result<(RouteId, PathId), MultipathError> {
        if let Some(ref need) = self.fresh_recovery {
            return Err(MultipathError::ConnectionFenced(need.clone()));
        }

        if let Some((association_id, offered, minimum)) =
            self.policy.stale_relay_minimum(route.owner)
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

        // Advance relay generation ownership monotonically: any older in-flight validation
        // for the same association is immediately superseded before opening the new path.
        if let RouteOwner::Relay {
            association_id,
            generation,
        } = route.owner
        {
            self.policy
                .advance_relay_generation(association_id, generation);
            self.supersede_older_relay_generations(association_id, generation);
        }

        let open_attempt = self.conn.open_path(route.tuple, PathStatus::Backup);
        let Some(path_id) = open_attempt.path_id() else {
            // Immediate rejection (MaxPathIdReached / RemoteCidsExhausted / InvalidRemoteAddress).
            // Never abandon a validated permitted survivor to free IDs!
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

            // If no healthy validated survivor exists, produce an explicit FreshRecoveryNeed
            // and fence the connection promptly.
            if !self.has_healthy_survivor() {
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
            route_id,
            path_id,
            owner: route.owner,
            tuple: route.tuple,
            preference: route.preference,
            role: PathRole::Validating,
            promote_on_ready,
            opened_at: now,
            local_validated: false,
            remote_validated: false,
            local_status: PathStatus::Backup,
            remote_status: None,
            permitted: true,
            superseded: false,
            dead: false,
            last_largest_acked: None,
            last_on_path_responses: 0,
            last_progress_at: now,
            last_probe_sent_at: now,
            suspect_since: None,
            probe_waiting_ack: false,
            validation_waiters: Vec::new(),
            revalidation: None,
        };
        self.routes.insert(path_id, entry);
        self.route_to_path.insert(route_id, path_id);
        self.prune_retired_routes();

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
        if entry.superseded {
            let _ = reply.send(Err(MultipathError::Superseded { route_id, path_id }));
            return;
        }
        if !entry.permitted {
            let _ = reply.send(Err(MultipathError::PolicyDenied(entry.owner)));
            return;
        }
        if entry.dead || matches!(entry.role, PathRole::Retiring | PathRole::Retired) {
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
        entry.superseded = true;
        entry.promote_on_ready = false;
        entry.resolve_validation_waiters(Err(MultipathError::Superseded { route_id, path_id }));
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
        if entry.superseded {
            return Err(MultipathError::Superseded { route_id, path_id });
        }
        if !entry.permitted {
            return Err(MultipathError::PolicyDenied(entry.owner));
        }
        if !entry.is_both_ends_validated() {
            return Err(MultipathError::ValidationFailed {
                path_id,
                reason: "path has not been validated at both client and server".into(),
            });
        }
        if entry.dead || matches!(entry.role, PathRole::Retiring | PathRole::Retired) {
            return Err(MultipathError::ValidationFailed {
                path_id,
                reason: "path is dead or retiring".into(),
            });
        }

        self.promote_path(path_id, PromotionReason::ExplicitSwitch);
        Ok(path_id)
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
        let Some(entry) = self.routes.get(&path_id) else {
            let _ = reply.send(Err(MultipathError::UnknownRoute(route_id.to_string())));
            return;
        };
        if entry.superseded {
            let _ = reply.send(Err(MultipathError::Superseded { route_id, path_id }));
            return;
        }
        if !entry.permitted {
            let _ = reply.send(Err(MultipathError::PolicyDenied(entry.owner)));
            return;
        }
        if matches!(entry.role, PathRole::Retiring | PathRole::Retired) {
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
            entry.role = PathRole::Revalidating;
            match entry.revalidation.as_mut() {
                Some(existing) => existing.waiters.push(reply),
                None => {
                    entry.revalidation = Some(PendingRevalidation {
                        baseline_responses,
                        started_at: now,
                        waiters: vec![reply],
                    });
                }
            }
        }
    }

    fn handle_mark_path_doubtful(&mut self, path_id: PathId) -> Result<(), MultipathError> {
        let now = Instant::now();
        if !self.routes.contains_key(&path_id) {
            return Err(MultipathError::UnknownRoute(path_id.to_string()));
        }

        // Spec #1168: "When a path looks doubtful validate survivors and prepare
        // alternatives together." Probe both the doubtful path and every validated
        // permitted survivor immediately.
        let targets: Vec<PathId> = self
            .routes
            .values()
            .filter(|e| {
                e.path_id == path_id
                    || (e.is_validated_permitted_survivor()
                        && !matches!(e.role, PathRole::Retiring | PathRole::Retired))
            })
            .map(|e| e.path_id)
            .collect();

        for target in targets {
            // Snapshot current progress BEFORE queuing probes so pre-cut ACKs or
            // responses cannot falsely clear suspect tracking on the next tick.
            let baseline = self.conn.path_progress(target);
            if let Some(path) = self.conn.path(target) {
                let _ = path.probe();
                let _ = path.ping();
            }
            if let Some(entry) = self.routes.get_mut(&target) {
                if let Some(p) = baseline {
                    entry.last_largest_acked = p.largest_acked_packet;
                    entry.last_on_path_responses = p.on_path_responses;
                }
                entry.last_probe_sent_at = now;
                entry.probe_waiting_ack = true;
                if target == path_id {
                    entry.suspect_since.get_or_insert(now);
                }
            }
        }
        Ok(())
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
                !matches!(e.role, PathRole::Retiring | PathRole::Retired)
                    && Some(e.path_id) != self.active_primary
                    && !e.is_healthy_survivor()
                    && (e.dead || e.superseded || !e.permitted || e.role == PathRole::Suspect)
            })
            .map(|e| {
                let reason = if !e.permitted {
                    RetireReason::PolicyCut
                } else if e.superseded {
                    RetireReason::Superseded
                } else {
                    RetireReason::DeadRoute
                };
                (e.path_id, reason)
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
        if path.close().is_ok()
            && let Some(entry) = self.routes.get_mut(&path_id)
        {
            entry.role = PathRole::Retiring;
            entry.dead = true;
            entry.local_status = PathStatus::Backup;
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
                owner: entry.owner,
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
        self.check_credit_replenished();
    }

    fn on_path_established(&mut self, id: PathId) {
        let now = Instant::now();
        let Some(entry) = self.routes.get_mut(&id) else {
            return;
        };

        // Fence late validation completions for superseded, cancelled, expired, or
        // policy-revoked candidates!
        if entry.superseded
            || !entry.permitted
            || matches!(entry.role, PathRole::Retiring | PathRole::Retired)
        {
            let owner = entry.owner;
            self.ignored_late_validations += 1;
            let _ = self
                .event_tx
                .send(MultipathEvent::LateValidationIgnored { path_id: id, owner });
            let _ = self.try_close_path(id, RetireReason::LateValidation);
            return;
        }

        entry.local_validated = true;
        entry.last_progress_at = now;
        if let Some(p) = self.conn.path_progress(id) {
            entry.last_largest_acked = p.largest_acked_packet;
            entry.last_on_path_responses = p.on_path_responses;
        }

        let promote_on_ready = entry.promote_on_ready;
        let both_ready = entry.is_both_ends_validated();

        if both_ready {
            self.complete_both_ends_validation(id);
            return;
        }

        // Emergency replacement path: if the caller asked to promote on ready AND there is
        // no healthy primary available (so the server's PATH_STATUS_BACKUP confirmation
        // would be trapped on a dead primary), immediately move our scheduler onto `id`
        // so PATH_STATUS_AVAILABLE(id) + PATH_STATUS_BACKUP(old) travel over `id` itself.
        // We STILL wait for server's RemoteStatus before marking `remote_validated = true`.
        let primary_unhealthy = self.active_primary.is_none_or(|pid| {
            pid != id
                && self
                    .routes
                    .get(&pid)
                    .is_none_or(|p| !p.is_healthy_survivor())
        });
        if promote_on_ready && primary_unhealthy {
            self.promote_path(id, PromotionReason::EmergencyReplacement);
        }
    }

    fn on_remote_status(&mut self, id: PathId, status: PathStatus) {
        let now = Instant::now();
        let Some(entry) = self.routes.get_mut(&id) else {
            return;
        };

        if entry.superseded
            || !entry.permitted
            || matches!(entry.role, PathRole::Retiring | PathRole::Retired)
        {
            let owner = entry.owner;
            self.ignored_late_validations += 1;
            let _ = self
                .event_tx
                .send(MultipathEvent::LateValidationIgnored { path_id: id, owner });
            let _ = self.try_close_path(id, RetireReason::LateValidation);
            return;
        }

        let was_both_ready = entry.is_both_ends_validated();
        entry.remote_status = Some(status);
        entry.remote_validated = true;
        entry.last_progress_at = now;

        if !was_both_ready && entry.is_both_ends_validated() {
            self.complete_both_ends_validation(id);
            return;
        }

        // Coordinate when the server initiates failover (e.g. uplink-only silent failure on
        // the client's active path caused the server to promote the validated backup).
        if entry.is_validated_permitted_survivor()
            && status == PathStatus::Available
            && self.active_primary != Some(id)
        {
            let active_marked_backup_by_server = self.active_primary.is_none_or(|pid| {
                self.routes.get(&pid).is_none_or(|p| {
                    p.remote_status == Some(PathStatus::Backup)
                        || p.suspect_since.is_some()
                        || !p.is_healthy_survivor()
                })
            });
            if active_marked_backup_by_server {
                self.promote_path(id, PromotionReason::PeerStatusCoordination);
            }
        }
    }

    fn complete_both_ends_validation(&mut self, id: PathId) {
        let (route_id, owner, promote_on_ready) = {
            let Some(entry) = self.routes.get_mut(&id) else {
                return;
            };
            if entry.role == PathRole::Validating {
                entry.role = PathRole::Standby;
            }
            entry.resolve_validation_waiters(Ok(id));
            (entry.route_id, entry.owner, entry.promote_on_ready)
        };

        let _ = self.event_tx.send(MultipathEvent::PathValidatedBothEnds {
            route_id,
            path_id: id,
            owner,
        });

        if promote_on_ready && self.active_primary != Some(id) {
            let reason = if self.active_primary.is_none_or(|pid| {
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
    }

    fn on_path_abandoned(&mut self, id: PathId) {
        let owner = if let Some(entry) = self.routes.get_mut(&id) {
            let already_retiring = matches!(entry.role, PathRole::Retiring | PathRole::Retired);
            entry.role = PathRole::Retiring;
            entry.dead = true;
            entry.local_status = PathStatus::Backup;
            entry.resolve_validation_waiters(Err(MultipathError::ValidationFailed {
                path_id: id,
                reason: "path abandoned".into(),
            }));
            entry.resolve_revalidation_waiters(Err(MultipathError::ValidationFailed {
                path_id: id,
                reason: "path abandoned".into(),
            }));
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
            if let Some(survivor) = self.best_healthy_survivor(Some(id)) {
                self.promote_path(survivor, PromotionReason::PeerStatusCoordination);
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
        let tracked: Vec<PathId> = self.routes.keys().copied().collect();
        for pid in tracked {
            if let Some(progress) = self.conn.path_progress(pid) {
                if progress.abandoned {
                    self.on_path_abandoned(pid);
                } else {
                    if progress.validated
                        && self.routes.get(&pid).is_some_and(|e| !e.local_validated)
                    {
                        self.on_path_established(pid);
                    }
                    if let Some(remote) = progress.remote_status
                        && self
                            .routes
                            .get(&pid)
                            .is_some_and(|e| e.remote_status != Some(remote))
                    {
                        self.on_remote_status(pid, remote);
                    }
                }
            }
        }
    }

    fn on_tick(&mut self) {
        if self.fresh_recovery.is_some() {
            return;
        }

        let now = Instant::now();
        self.check_credit_replenished();

        // 1. Expire timed-out candidate validations and retire them so late completions
        //    are rejected and path-ID / peer-CID credit is replenished.
        let timed_out_validations: Vec<PathId> = self
            .routes
            .values()
            .filter(|e| {
                e.role == PathRole::Validating
                    && !e.superseded
                    && !e.is_both_ends_validated()
                    && now.saturating_duration_since(e.opened_at)
                        >= self.config.timings.validation_timeout
            })
            .map(|e| e.path_id)
            .collect();

        for pid in timed_out_validations {
            if let Some(entry) = self.routes.get_mut(&pid) {
                entry.superseded = true;
                entry.dead = true;
                entry.promote_on_ready = false;
                entry.resolve_validation_waiters(Err(MultipathError::ValidationFailed {
                    path_id: pid,
                    reason: "timed out awaiting validation at both endpoints".into(),
                }));
            }
            let _ = self.try_close_path(pid, RetireReason::ValidationTimedOut);
        }

        // 2. Check active on-path revalidations (for switch-back).
        let revalidating: Vec<PathId> = self
            .routes
            .values()
            .filter(|e| e.revalidation.is_some())
            .map(|e| e.path_id)
            .collect();

        for pid in revalidating {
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
                    entry.dead = false;
                    entry.suspect_since = None;
                    entry.probe_waiting_ack = false;
                    entry.last_progress_at = now;
                    if let Some(p) = progress {
                        entry.last_largest_acked = p.largest_acked_packet;
                        entry.last_on_path_responses = p.on_path_responses;
                    }
                    entry.resolve_revalidation_waiters(Ok(pid));
                }
                self.promote_path(pid, PromotionReason::SwitchBackRevalidated);
            } else if expired && let Some(entry) = self.routes.get_mut(&pid) {
                entry.role = PathRole::Suspect;
                entry.resolve_revalidation_waiters(Err(MultipathError::ValidationFailed {
                    path_id: pid,
                    reason: "revalidation PATH_CHALLENGE received no on-path PATH_RESPONSE".into(),
                }));
            }
        }

        // 3. Refresh progress for all non-primary survivors (e.g. after mark_path_doubtful).
        let standby_ids: Vec<PathId> = self
            .routes
            .values()
            .filter(|e| {
                Some(e.path_id) != self.active_primary
                    && e.is_validated_permitted_survivor()
                    && e.revalidation.is_none()
            })
            .map(|e| e.path_id)
            .collect();
        for pid in standby_ids {
            if let Some(p) = self.conn.path_progress(pid)
                && let Some(entry) = self.routes.get_mut(&pid)
            {
                // Non-primary standby paths rely on on-path PATH_RESPONSE proof when probed
                // (since PATH_ACK for a PING can return over the active primary).
                if p.on_path_responses > entry.last_on_path_responses {
                    entry.last_largest_acked = p.largest_acked_packet;
                    entry.last_on_path_responses = p.on_path_responses;
                    entry.last_progress_at = now;
                    entry.suspect_since = None;
                    entry.probe_waiting_ack = false;
                } else if entry.probe_waiting_ack
                    && now.saturating_duration_since(entry.last_probe_sent_at)
                        >= self.config.timings.suspect_silence_timeout
                {
                    entry.suspect_since.get_or_insert(entry.last_probe_sent_at);
                    entry.role = PathRole::Suspect;
                }
            }
        }

        // 4. Measure transport progress on active primary independently of agent output.
        let Some(primary_id) = self.active_primary else {
            self.evaluate_total_loss();
            return;
        };
        let Some(progress) = self.conn.path_progress(primary_id) else {
            return;
        };
        if progress.abandoned {
            self.on_path_abandoned(primary_id);
            self.evaluate_total_loss();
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
                // Periodically probe a quiet active path so silence detection does not
                // depend on application / agent output.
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
                entry.dead = true;
            }

            if let Some(survivor) = self.best_healthy_survivor(Some(primary_id)) {
                self.promote_path(survivor, PromotionReason::SuspectPrimarySilence);
            } else {
                self.evaluate_total_loss();
            }
        }
    }

    /// Evaluates whether every route has failed with no validating candidate and no
    /// replacement credit left; when so, emits an explicit [`FreshRecoveryNeed`].
    fn evaluate_total_loss(&mut self) {
        if self.fresh_recovery.is_some() {
            return;
        }
        if self.has_healthy_survivor() {
            return;
        }
        let has_validating = self
            .routes
            .values()
            .any(|e| e.role == PathRole::Validating && !e.superseded && e.permitted);
        if has_validating {
            return;
        }
        // Only declare automatic total loss when no replacement credit exists to open a
        // spare path (if a spare exists, callers can still call `open_replacement`).
        let capacity = self.conn.multipath_capacity();
        let has_usable_spare = capacity.is_some_and(|c| c.usable_replacement_paths > 0);
        if !has_usable_spare {
            let last_open_error = capacity.map(|c| {
                if c.remaining_path_ids == 0 {
                    PathError::MaxPathIdReached
                } else {
                    PathError::RemoteCidsExhausted
                }
            });
            let _ = self.fence_connection(
                FreshRecoveryReason::AllRoutesLostNoCredit { last_open_error },
                true,
                b"all routes lost no credit",
            );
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

        // Demote all other non-retired paths to Backup so both schedulers concentrate
        // stream frames onto `target_id`.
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
                    let _ = if Some(other_id) == old_primary {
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
            entry.promote_on_ready = false;
            entry.suspect_since = None;
            entry.probe_waiting_ack = false;
            entry.dead = false;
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

    fn best_healthy_survivor(&self, exclude: Option<PathId>) -> Option<PathId> {
        self.routes
            .values()
            .filter(|e| Some(e.path_id) != exclude && e.is_healthy_survivor())
            .max_by_key(|e| (e.preference, e.path_id))
            .map(|e| e.path_id)
    }

    fn supersede_older_relay_generations(&mut self, association_id: u64, new_generation: u64) {
        let stale: Vec<PathId> = self
            .routes
            .values()
            .filter(|e| {
                !matches!(e.role, PathRole::Retiring | PathRole::Retired)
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

        for pid in stale {
            if let Some(entry) = self.routes.get_mut(&pid) {
                entry.superseded = true;
                entry.permitted = false;
                entry.promote_on_ready = false;
                let route_id = entry.route_id;
                entry.resolve_validation_waiters(Err(MultipathError::Superseded {
                    route_id,
                    path_id: pid,
                }));
                entry.resolve_revalidation_waiters(Err(MultipathError::Superseded {
                    route_id,
                    path_id: pid,
                }));
            }
            // Only close immediately if another open path exists (otherwise wait for the
            // new generation path to open and validate, or policy cut will fence).
            if self.open_path_count() > 1 && self.active_primary != Some(pid) {
                let _ = self.try_close_path(pid, RetireReason::Superseded);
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
                entry.promote_on_ready = false;
                let owner = entry.owner;
                entry.resolve_validation_waiters(Err(MultipathError::PolicyDenied(owner)));
                entry.resolve_revalidation_waiters(Err(MultipathError::PolicyDenied(owner)));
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

        // Promote a permitted validated survivor BEFORE closing revoked paths so the
        // connection and its HTTP/3 streams survive uninterrupted.
        if self
            .active_primary
            .is_none_or(|pid| revoked_paths.contains(&pid))
            && let Some(survivor) = self.best_healthy_survivor(None).or_else(|| {
                self.routes
                    .values()
                    .find(|e| e.is_validated_permitted_survivor())
                    .map(|e| e.path_id)
            })
        {
            self.promote_path(survivor, PromotionReason::PolicyCutFailover);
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
                .map(|e| (e.route_id, e.path_id));
            let Some((rid, pid)) = oldest_retired else {
                break;
            };
            self.routes.remove(&pid);
            self.route_to_path.remove(&rid);
        }
    }

    fn build_snapshot(&self) -> MultipathSnapshot {
        let mut routes: Vec<_> = self
            .routes
            .values()
            .map(ClientPathEntry::snapshot)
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

impl MultipathError {
    fn last_open_path(path_id: PathId) -> Self {
        Self::ValidationFailed {
            path_id,
            reason: "cannot close the last remaining open path".into(),
        }
    }
}
