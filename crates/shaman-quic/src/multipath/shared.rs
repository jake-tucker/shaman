//! Shared route metadata, transport-level liveness monitoring, credit-replenishment
//! observation, and snapshot helpers used by both client and server multipath coordinators.

use std::time::{Duration, Instant};

use noq::{Connection, FourTuple, MultipathCapacity, PathId, PathProgress, PathStatus};
use tokio::sync::broadcast;

use crate::multipath::{
    config::MultipathTimings,
    model::{
        FreshRecoveryNeed, ManagedRouteSnapshot, MultipathEvent, MultipathSnapshot, PathRole,
        RouteId, RouteOwner, RoutePreference,
    },
};

/// Result of sampling transport-level liveness on an active primary path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PrimaryLivenessSample {
    /// `true` on the tick when the primary first enters the doubtful state (organic doubt),
    /// signalling the caller to validate surviving standbys immediately.
    pub newly_doubtful: bool,
    /// `Some(elapsed)` once uninterrupted transport silence has reached or exceeded
    /// `timings.suspect_silence_timeout`.
    pub silence_elapsed: Option<Duration>,
}

/// Transport-level liveness state tracked per path, independent of application/agent output.
#[derive(Clone, Debug)]
pub(crate) struct PathLiveness {
    pub last_largest_acked: Option<u64>,
    pub last_on_path_responses: u64,
    pub last_progress_at: Instant,
    pub last_probe_sent_at: Instant,
    pub suspect_since: Option<Instant>,
    pub probe_waiting_ack: bool,
    pub probe_confirmed: bool,
    pub organic_doubt_probed: bool,
}

impl PathLiveness {
    pub(crate) fn new(now: Instant, progress: Option<PathProgress>) -> Self {
        Self {
            last_largest_acked: progress.and_then(|p| p.largest_acked_packet),
            last_on_path_responses: progress.map_or(0, |p| p.on_path_responses),
            last_progress_at: now,
            last_probe_sent_at: now,
            suspect_since: None,
            probe_waiting_ack: false,
            probe_confirmed: false,
            organic_doubt_probed: false,
        }
    }

    /// Restart the silence window only once the route returns. Require a
    /// new answer before a standby can compete for promotion.
    pub(crate) fn invalidate_proof(&mut self, suspect_since: Option<Instant>) {
        self.probe_confirmed = false;
        self.probe_waiting_ack = false;
        self.organic_doubt_probed = false;
        self.suspect_since = suspect_since;
    }

    pub(crate) fn reset_healthy(&mut self, now: Instant, progress: Option<PathProgress>) {
        if let Some(p) = progress {
            self.last_largest_acked = p.largest_acked_packet;
            self.last_on_path_responses = p.on_path_responses;
        }
        self.last_progress_at = now;
        self.last_probe_sent_at = now;
        self.suspect_since = None;
        self.probe_waiting_ack = false;
        self.probe_confirmed = false;
        self.organic_doubt_probed = false;
    }

    /// Snapshots the current baseline BEFORE queuing on-path probes so pre-cut ACKs or
    /// responses cannot falsely clear doubt on the next tick.
    pub(crate) fn begin_probe(
        &mut self,
        now: Instant,
        baseline: Option<PathProgress>,
        mark_suspect: bool,
    ) {
        if let Some(p) = baseline {
            self.last_largest_acked = p.largest_acked_packet;
            self.last_on_path_responses = p.on_path_responses;
        }
        self.last_probe_sent_at = now;
        self.probe_waiting_ack = true;
        self.probe_confirmed = false;
        if mark_suspect {
            self.suspect_since.get_or_insert(now);
        }
    }

    /// Samples transport progress on the active primary path using actual ack-eliciting
    /// packet tracking (`PathProgress::has_unacked_ack_eliciting`), never firing on
    /// non-ack-eliciting `ACK`-only packets.
    pub(crate) fn sample_primary(
        &mut self,
        conn: &Connection,
        path_id: PathId,
        progress: PathProgress,
        now: Instant,
        timings: &MultipathTimings,
        idle_due: bool,
    ) -> PrimaryLivenessSample {
        let ack_advanced = progress.largest_acked_packet > self.last_largest_acked;
        let challenge_advanced = progress.on_path_responses > self.last_on_path_responses;
        if ack_advanced || challenge_advanced {
            self.last_largest_acked = progress.largest_acked_packet;
            self.last_on_path_responses = progress.on_path_responses;
            self.last_progress_at = now;
            self.suspect_since = None;
            self.probe_waiting_ack = false;
            self.organic_doubt_probed = false;
            return PrimaryLivenessSample {
                newly_doubtful: false,
                silence_elapsed: None,
            };
        }

        // Periodically probe a quiet active path so liveness is measured independently
        // of application / agent output.
        if idle_due
            && let Some(path) = conn.path(path_id)
            && path.ping().is_ok()
        {
            self.last_probe_sent_at = now;
            self.probe_waiting_ack = true;
        }

        let unacked_outstanding = self.probe_waiting_ack || progress.has_unacked_ack_eliciting();
        if !unacked_outstanding {
            return PrimaryLivenessSample {
                newly_doubtful: false,
                silence_elapsed: None,
            };
        }

        let since = *self.suspect_since.get_or_insert(now);
        let elapsed = now.saturating_duration_since(since);
        let doubt_threshold = timings
            .probe_interval
            .min(timings.suspect_silence_timeout / 2);
        let newly_doubtful = if !self.organic_doubt_probed && elapsed >= doubt_threshold {
            self.organic_doubt_probed = true;
            true
        } else {
            false
        };
        let silence_elapsed = (elapsed >= timings.suspect_silence_timeout).then_some(elapsed);

        PrimaryLivenessSample {
            newly_doubtful,
            silence_elapsed,
        }
    }
}

/// Shared metadata tracked for every managed route on both client and server coordinators.
#[derive(Clone, Debug)]
pub(crate) struct RouteMeta {
    pub route_id: RouteId,
    pub path_id: PathId,
    pub owner: RouteOwner,
    pub tuple: FourTuple,
    pub preference: RoutePreference,
    pub role: PathRole,
    pub local_validated: bool,
    pub remote_validated: bool,
    pub local_status: PathStatus,
    pub remote_status: Option<PathStatus>,
    pub permitted: bool,
    pub superseded: bool,
    pub dead: bool,
    pub liveness: PathLiveness,
}

impl RouteMeta {
    pub(crate) fn is_both_ends_validated(&self) -> bool {
        self.local_validated && self.remote_validated
    }

    pub(crate) fn is_retiring_or_retired(&self) -> bool {
        matches!(self.role, PathRole::Retiring | PathRole::Retired)
    }

    pub(crate) fn is_validated_permitted_survivor(&self, require_remote_validated: bool) -> bool {
        self.local_validated
            && (!require_remote_validated || self.remote_validated)
            && self.permitted
            && !self.superseded
            && !self.dead
            && !self.is_retiring_or_retired()
    }

    pub(crate) fn is_healthy_survivor(&self, require_remote_validated: bool) -> bool {
        self.is_validated_permitted_survivor(require_remote_validated)
            && self.liveness.suspect_since.is_none()
    }

    pub(crate) fn is_stale_or_blocked_for_late_event(&self) -> bool {
        self.superseded || !self.permitted || self.is_retiring_or_retired()
    }

    pub(crate) fn snapshot(&self) -> ManagedRouteSnapshot {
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

/// Checks whether multipath capacity increased since `last_capacity` and emits
/// [`MultipathEvent::CreditReplenished`] when so.
pub(crate) fn observe_credit_replenished(
    conn: &Connection,
    last_capacity: &mut Option<MultipathCapacity>,
    event_tx: &broadcast::Sender<MultipathEvent>,
) {
    let current = conn.multipath_capacity();
    if let (Some(prev), Some(curr)) = (*last_capacity, current)
        && (curr.effective_max_path_id > prev.effective_max_path_id
            || curr.usable_replacement_paths > prev.usable_replacement_paths)
    {
        let _ = event_tx.send(MultipathEvent::CreditReplenished { capacity: curr });
    }
    *last_capacity = current;
}

/// Builds a deterministic, route-ID-sorted [`MultipathSnapshot`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_multipath_snapshot<'a>(
    conn: &Connection,
    active_primary: Option<PathId>,
    metas: impl Iterator<Item = &'a RouteMeta>,
    fresh_recovery: &Option<FreshRecoveryNeed>,
    ignored_late_validations: u64,
    promotions: u64,
    retirements: u64,
) -> MultipathSnapshot {
    let mut routes: Vec<_> = metas.map(RouteMeta::snapshot).collect();
    routes.sort_by_key(|r| r.route_id);
    MultipathSnapshot {
        connection_stable_id: conn.stable_id(),
        active_primary,
        routes,
        capacity: conn.multipath_capacity(),
        fresh_recovery: fresh_recovery.clone(),
        ignored_late_validations,
        promotions,
        retirements,
    }
}
