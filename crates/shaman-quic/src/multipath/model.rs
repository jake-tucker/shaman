//! Domain model for coordinated QUIC multipath routes, ownership, distinct relay
//! generations, policy cuts, and explicit fresh-recovery outcomes (#1186, Spec #1168).

use std::{
    collections::{HashMap, HashSet},
    fmt,
    net::SocketAddr,
    time::Duration,
};

use noq::{FourTuple, MultipathCapacity, PathError, PathId, PathStatus};

/// Unique monotonic local identifier assigned to each managed route attempt on a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RouteId(pub u64);

impl fmt::Display for RouteId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "route#{}", self.0)
    }
}

/// Authority that owns and permits a QUIC path, preserving distinct relay generations
/// for later Phase 3/4 relay integration (ADR-0122, #1186).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RouteOwner {
    /// Direct LAN / configured / manual UDP route.
    Direct,
    /// NAT-traversed punched direct UDP route (depends on an open direct listener).
    PunchedDirect,
    /// Relay-carried QUIC packet route identified by association and monotonic generation.
    Relay {
        association_id: u64,
        generation: u64,
    },
}

impl RouteOwner {
    pub const fn is_direct(self) -> bool {
        matches!(self, Self::Direct | Self::PunchedDirect)
    }

    pub const fn is_punched_direct(self) -> bool {
        matches!(self, Self::PunchedDirect)
    }

    pub const fn is_relay(self) -> bool {
        matches!(self, Self::Relay { .. })
    }

    pub const fn relay_association_id(self) -> Option<u64> {
        match self {
            Self::Relay { association_id, .. } => Some(association_id),
            Self::Direct | Self::PunchedDirect => None,
        }
    }

    pub const fn relay_generation(self) -> Option<u64> {
        match self {
            Self::Relay { generation, .. } => Some(generation),
            Self::Direct | Self::PunchedDirect => None,
        }
    }
}

/// Ordered transport route preference (higher value = more preferred, matching ADR-0121:
/// direct QUIC ahead of punched direct QUIC ahead of relayed QUIC).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RoutePreference {
    RelayedQuic = 1,
    PunchedDirectQuic = 2,
    DirectQuic = 3,
}

impl RoutePreference {
    pub const fn default_for(owner: RouteOwner) -> Self {
        match owner {
            RouteOwner::Direct => Self::DirectQuic,
            RouteOwner::PunchedDirect => Self::PunchedDirectQuic,
            RouteOwner::Relay { .. } => Self::RelayedQuic,
        }
    }
}

/// Description of a route candidate or initial path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouteDescriptor {
    pub owner: RouteOwner,
    pub tuple: FourTuple,
    pub preference: RoutePreference,
}

impl RouteDescriptor {
    pub fn new(owner: RouteOwner, tuple: impl Into<FourTuple>) -> Self {
        Self {
            owner,
            tuple: tuple.into(),
            preference: RoutePreference::default_for(owner),
        }
    }

    pub fn from_remote(owner: RouteOwner, remote: SocketAddr) -> Self {
        Self::new(owner, FourTuple::from_remote(remote))
    }

    pub const fn with_preference(mut self, preference: RoutePreference) -> Self {
        self.preference = preference;
        self
    }
}

/// Live route authorisation policy evaluated on both client and server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutePolicy {
    pub allow_direct: bool,
    pub allow_punched_direct: bool,
    pub allow_relay: bool,
    pub revoked_relay_associations: HashSet<u64>,
    /// Minimum permitted generation per relay association. Any relay route whose
    /// `generation < min_generation` is superseded and rejected.
    pub min_relay_generation: HashMap<u64, u64>,
}

impl Default for RoutePolicy {
    fn default() -> Self {
        Self {
            allow_direct: true,
            allow_punched_direct: true,
            allow_relay: true,
            revoked_relay_associations: HashSet::new(),
            min_relay_generation: HashMap::new(),
        }
    }
}

/// Details of a rejected relay generation that fell behind the association's monotonic
/// minimum permitted generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaleRelayGeneration {
    pub association_id: u64,
    pub offered: u64,
    pub minimum: u64,
}

impl RoutePolicy {
    /// Returns `true` when `owner` is currently permitted under this policy.
    pub fn is_permitted(&self, owner: RouteOwner) -> bool {
        match owner {
            RouteOwner::Direct => self.allow_direct,
            RouteOwner::PunchedDirect => self.allow_direct && self.allow_punched_direct,
            RouteOwner::Relay {
                association_id,
                generation,
            } => {
                self.allow_relay
                    && !self.revoked_relay_associations.contains(&association_id)
                    && self
                        .min_relay_generation
                        .get(&association_id)
                        .is_none_or(|&min_gen| generation >= min_gen)
            }
        }
    }

    /// Checks whether `owner` violates the minimum generation recorded for its relay
    /// association, returning [`StaleRelayGeneration`] when stale.
    pub fn stale_relay_minimum(&self, owner: RouteOwner) -> Option<StaleRelayGeneration> {
        let RouteOwner::Relay {
            association_id,
            generation,
        } = owner
        else {
            return None;
        };
        let &minimum = self.min_relay_generation.get(&association_id)?;
        (generation < minimum).then_some(StaleRelayGeneration {
            association_id,
            offered: generation,
            minimum,
        })
    }

    /// Advances the minimum permitted generation for `association_id` monotonically,
    /// superseding any older generation.
    pub fn advance_relay_generation(&mut self, association_id: u64, generation: u64) {
        let entry = self
            .min_relay_generation
            .entry(association_id)
            .or_insert(generation);
        if generation > *entry {
            *entry = generation;
        }
    }

    /// Applies a non-terminal [`PolicyCut`] to this policy. Returns `true` if the cut
    /// terminates the entire connection (`PeerRemoved` or `ServingShutdown`).
    pub fn apply_cut(&mut self, cut: PolicyCut) -> bool {
        match cut {
            PolicyCut::DisableDirect => {
                self.allow_direct = false;
                self.allow_punched_direct = false;
                false
            }
            PolicyCut::DisablePunchedDirect => {
                self.allow_punched_direct = false;
                false
            }
            PolicyCut::DisableRelay => {
                self.allow_relay = false;
                false
            }
            PolicyCut::RevokeRelayAssociation { association_id } => {
                self.revoked_relay_associations.insert(association_id);
                false
            }
            PolicyCut::SupersedeRelayGeneration {
                association_id,
                min_generation,
            } => {
                self.advance_relay_generation(association_id, min_generation);
                false
            }
            PolicyCut::PeerRemoved | PolicyCut::ServingShutdown => {
                self.allow_direct = false;
                self.allow_punched_direct = false;
                self.allow_relay = false;
                true
            }
        }
    }
}

/// Explicit policy cut applied to a live multipath connection (ADR-0121, ADR-0122, #1186).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyCut {
    /// Direct listener closed or direct way disabled (cuts both direct and punched paths).
    DisableDirect,
    /// Punched direct paths disabled while non-punched direct and relay remain independent.
    DisablePunchedDirect,
    /// Relay login lost or relay disabled (cuts all relay paths; independent direct survives).
    DisableRelay,
    /// One specific relay association was explicitly cut.
    RevokeRelayAssociation { association_id: u64 },
    /// Relay association recovered into a newer generation; all older generations are revoked.
    SupersedeRelayGeneration {
        association_id: u64,
        min_generation: u64,
    },
    /// Peer was removed; ends the entire connection immediately.
    PeerRemoved,
    /// Serving was turned off; ends the entire connection immediately.
    ServingShutdown,
}

/// Summary returned after applying a [`PolicyCut`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyCutOutcome {
    pub cut: PolicyCut,
    pub revoked_paths: Vec<PathId>,
    pub surviving_paths: Vec<PathId>,
    pub active_primary: Option<PathId>,
    pub fresh_recovery: Option<FreshRecoveryNeed>,
}

/// Lifecycle role of a managed route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathRole {
    Primary,
    Standby,
    Validating,
    Revalidating,
    Suspect,
    Retiring,
    Retired,
}

/// Reason why a path was promoted on a scheduler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromotionReason {
    ExplicitSwitch,
    SwitchBackRevalidated,
    SuspectPrimarySilence,
    SourceAddressLost,
    PeerStatusCoordination,
    PolicyCutFailover,
    EmergencyReplacement,
}

/// Reason why a path was retired via `PATH_ABANDON`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetireReason {
    Explicit,
    DeadRoute,
    ValidationFailed,
    ValidationTimedOut,
    Superseded,
    LateValidation,
    PolicyCut,
    RemoteAbandoned,
}

/// Read-only snapshot of a single managed route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedRouteSnapshot {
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
}

impl ManagedRouteSnapshot {
    /// Returns `true` when this route is validated at both endpoints, permitted by
    /// current policy, not superseded, not dead, and not retiring/retired.
    pub const fn is_validated_permitted_survivor(&self) -> bool {
        self.local_validated
            && self.remote_validated
            && self.permitted
            && !self.superseded
            && !self.dead
            && !matches!(self.role, PathRole::Retiring | PathRole::Retired)
    }
}

/// Read-only snapshot of a coordinator's multipath state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultipathSnapshot {
    pub connection_stable_id: usize,
    pub active_primary: Option<PathId>,
    pub routes: Vec<ManagedRouteSnapshot>,
    pub capacity: Option<MultipathCapacity>,
    pub fresh_recovery: Option<FreshRecoveryNeed>,
    pub ignored_late_validations: u64,
    pub promotions: u64,
    pub retirements: u64,
}

/// Why the current QUIC connection can no longer retain live streams and requires
/// a fresh authenticated connection (or terminal stop).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FreshRecoveryReason {
    /// All routes are unusable and no replacement path ID or peer CID credit remains.
    AllRoutesLostNoCredit { last_open_error: Option<PathError> },
    /// All routes are unusable and replacement validation failed or timed out.
    AllRoutesLostValidationFailed,
    /// Policy revoked every remaining route on this connection.
    AllRoutesPolicyRevoked,
    /// Peer was removed; connection closed and fresh retries are not permitted.
    PeerRemoved,
    /// Serving stopped; connection closed and fresh retries are not permitted.
    ServingShutdown,
    /// Underlying QUIC connection closed.
    ConnectionClosed(String),
}

/// Explicit signal produced when the connection must be fenced and recovered afresh
/// with one publisher (Spec #1168 shipping condition 4, #1186).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreshRecoveryNeed {
    pub connection_stable_id: usize,
    pub reason: FreshRecoveryReason,
    /// Whether callers may open a fresh authenticated replacement connection.
    /// `false` on [`FreshRecoveryReason::PeerRemoved`] or [`FreshRecoveryReason::ServingShutdown`].
    pub retry_fresh_connection_permitted: bool,
    pub last_active_owner: Option<RouteOwner>,
    pub capacity_at_failure: Option<MultipathCapacity>,
}

/// Structured observable events emitted by client and server multipath coordinators.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MultipathEvent {
    PathOpened {
        route_id: RouteId,
        path_id: PathId,
        owner: RouteOwner,
    },
    PathValidatedBothEnds {
        route_id: RouteId,
        path_id: PathId,
        owner: RouteOwner,
    },
    PathPromoted {
        from: Option<PathId>,
        to: PathId,
        owner: RouteOwner,
        reason: PromotionReason,
    },
    PathSuspectSilent {
        path_id: PathId,
        elapsed: Duration,
    },
    PathRetired {
        path_id: PathId,
        owner: RouteOwner,
        reason: RetireReason,
    },
    LateValidationIgnored {
        path_id: PathId,
        owner: RouteOwner,
    },
    CreditReplenished {
        capacity: MultipathCapacity,
    },
    PolicyCutApplied {
        cut: PolicyCut,
        revoked_paths: Vec<PathId>,
        surviving_paths: Vec<PathId>,
    },
    FreshRecoveryRequired(FreshRecoveryNeed),
}

/// Atomic observation of a multipath QUIC connection's current primary path and
/// currently validated, permitted, ready standby backups (`#1279`).
///
/// Published together in a single `watch` revision so promoting a backup moves
/// it from `validated_backups` to `primary` atomically, and demoted primaries
/// are withheld from `validated_backups` until fresh validation succeeds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObservedMultipathPaths {
    /// Monotonically increasing observation sequence for this connection.
    pub seq: u64,
    /// Current scheduler primary path `(route_id, owner)`.
    pub primary: Option<(RouteId, RouteOwner)>,
    /// Currently validated, permitted, ready standby backups `(route_id, owner)`,
    /// sorted by `route_id` and excluding `primary` and any demoted primary
    /// awaiting fresh validation.
    pub validated_backups: Vec<(RouteId, RouteOwner)>,
}

/// Errors returned by multipath coordinator operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MultipathError {
    /// Servers never open QUIC multipath paths; only the QUIC client opens paths.
    ServerCannotOpenPath,
    /// Multipath was not negotiated on the underlying `noq::Connection`.
    MultipathNotNegotiated,
    /// Invalid configuration.
    InvalidConfig(String),
    /// A different network or a pause superseded an opening request.
    NetworkChanged,
    /// Route owner is denied by current policy.
    PolicyDenied(RouteOwner),
    /// Offered relay generation is older than an already known generation for the same association.
    StaleRelayGeneration {
        association_id: u64,
        offered: u64,
        minimum: u64,
    },
    /// Opening a non-replacement standby path would consume the reserved spare slot(s)
    /// while healthy survivors exist.
    ReservedSpareProtected {
        reserved_spare_paths: u32,
        capacity: MultipathCapacity,
    },
    /// No usable replacement path ID or peer CID credit is available.
    NoReplacementCredit {
        error: PathError,
        capacity: MultipathCapacity,
    },
    /// Path failed to validate or revalidate at both endpoints.
    ValidationFailed { path_id: PathId, reason: String },
    /// Candidate route was cancelled or superseded before completing.
    Superseded { route_id: RouteId, path_id: PathId },
    /// Refused to sacrifice a validated permitted survivor to free path IDs.
    RefusedToAbandonSurvivor { path_id: PathId },
    /// Connection has already been fenced for fresh recovery.
    ConnectionFenced(FreshRecoveryNeed),
    /// Route ID or Path ID is unknown.
    UnknownRoute(String),
    /// Coordinator driver task has stopped.
    CoordinatorStopped,
}

impl fmt::Display for MultipathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ServerCannotOpenPath => {
                f.write_str("QUIC server cannot open multipath paths; only the client opens paths")
            }
            Self::MultipathNotNegotiated => f.write_str("QUIC multipath was not negotiated"),
            Self::InvalidConfig(msg) => write!(f, "invalid multipath configuration: {msg}"),
            Self::NetworkChanged => f.write_str("network changed before opening the path"),
            Self::PolicyDenied(owner) => write!(f, "route {owner:?} is denied by policy"),
            Self::StaleRelayGeneration {
                association_id,
                offered,
                minimum,
            } => write!(
                f,
                "stale relay generation {offered} for association {association_id} (minimum {minimum})"
            ),
            Self::ReservedSpareProtected {
                reserved_spare_paths,
                capacity,
            } => write!(
                f,
                "standby open refused to preserve {reserved_spare_paths} reserved spare replacement path(s) (usable_with_cid={})",
                capacity.usable_replacement_paths
            ),
            Self::NoReplacementCredit { error, capacity } => write!(
                f,
                "no replacement multipath credit ({error}; remaining_ids={}, usable_with_cid={})",
                capacity.remaining_path_ids, capacity.usable_replacement_paths
            ),
            Self::ValidationFailed { path_id, reason } => {
                write!(f, "path {path_id} validation failed: {reason}")
            }
            Self::Superseded { route_id, path_id } => {
                write!(f, "{route_id} ({path_id}) was superseded")
            }
            Self::RefusedToAbandonSurvivor { path_id } => write!(
                f,
                "refused to abandon validated permitted survivor path {path_id} to free IDs"
            ),
            Self::ConnectionFenced(need) => {
                write!(f, "connection requires fresh recovery: {:?}", need.reason)
            }
            Self::UnknownRoute(msg) => write!(f, "unknown route: {msg}"),
            Self::CoordinatorStopped => f.write_str("multipath coordinator has stopped"),
        }
    }
}

impl std::error::Error for MultipathError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_generation_policy_monotonically_supersedes_older_generations() {
        let mut policy = RoutePolicy::default();
        let gen1 = RouteOwner::Relay {
            association_id: 7,
            generation: 1,
        };
        let gen2 = RouteOwner::Relay {
            association_id: 7,
            generation: 2,
        };
        let other_assoc = RouteOwner::Relay {
            association_id: 8,
            generation: 1,
        };

        assert!(policy.is_permitted(gen1));
        policy.advance_relay_generation(7, 2);
        assert!(!policy.is_permitted(gen1));
        assert_eq!(
            policy.stale_relay_minimum(gen1),
            Some(StaleRelayGeneration {
                association_id: 7,
                offered: 1,
                minimum: 2,
            })
        );
        assert!(policy.is_permitted(gen2));
        assert!(policy.is_permitted(other_assoc));

        // Lowering must be ignored.
        policy.advance_relay_generation(7, 1);
        assert!(!policy.is_permitted(gen1));
    }

    #[test]
    fn policy_cuts_keep_independent_route_classes_permitted() {
        let mut policy = RoutePolicy::default();
        let relay = RouteOwner::Relay {
            association_id: 1,
            generation: 1,
        };
        assert!(!policy.apply_cut(PolicyCut::DisableRelay));
        assert!(!policy.is_permitted(relay));
        assert!(policy.is_permitted(RouteOwner::Direct));
        assert!(policy.is_permitted(RouteOwner::PunchedDirect));

        let mut direct_cut = RoutePolicy::default();
        assert!(!direct_cut.apply_cut(PolicyCut::DisableDirect));
        assert!(!direct_cut.is_permitted(RouteOwner::Direct));
        assert!(!direct_cut.is_permitted(RouteOwner::PunchedDirect));
        assert!(direct_cut.is_permitted(relay));

        assert!(direct_cut.apply_cut(PolicyCut::PeerRemoved));
        assert!(!direct_cut.is_permitted(relay));
    }
}
