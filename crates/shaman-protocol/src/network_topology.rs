//! Authorised remote network topology disclosure and viewer coverage types
//! (Spec #1276 Phase 3, #1249, #1250, #1295, #1296).
//!
//! Two distinct wire boundaries live here:
//!
//! 1. **Pairing wire (`PROTOCOL_VERSION >= 157`, live connections & heartbeats `>= 158`)**:
//!    `GET /v1/network/topology` -> [`NetworkTopologySnapshot`] and
//!    `GET /v1/network/topology/events` -> SSE stream of [`NetworkTopologyEvent`],
//!    [`NetworkTopologyHeartbeat`], and [`NetworkTopologyWithdrawn`].
//!    Every enum that crosses the Pairing wire carries an `Unknown` fallback
//!    marked `x-unknown-kinds = "tolerated"` and registered in
//!    `crates/shaman-pairing-wire/src/fallbacks.rs` (ADR-0078).
//!    No credentials, session content, work activity, grants, posture ceilings,
//!    addresses, interfaces, or forwarded third-party reports ever cross this
//!    boundary.
//! 2. **Loopback administration wire**:
//!    `GET /v1/pairing/network/remote-topology` -> [`RemoteNetworkTopologySnapshot`]
//!    and `GET /v1/pairing/network/remote-topology/events` -> SSE stream of
//!    [`RemoteNetworkTopologySnapshot`].
//!    Aggregates this machine's authorised reporters (strictly over existing
//!    outgoing connections) and source coverage for the local desktop/iPhone
//!    viewer. Refused to all peers under ADR-0106 (`/v1/pairing/*`).

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{BackupEvidence, BackupPathState, RelayLegCarrier, ServingPathKind};

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// First pairing protocol version serving authorised filtered network topology
/// snapshots and events (`GET /v1/network/topology`,
/// `GET /v1/network/topology/events`; ADR-0078, #1295).
pub const NETWORK_TOPOLOGY_SINCE: u32 = 157;

/// First pairing protocol version adding live connection primary/backup paths,
/// reporting heartbeats, and explicit withdrawal events on
/// `GET /v1/network/topology/events` (ADR-0078, #1296).
pub const NETWORK_TOPOLOGY_LIVE_CONNECTIONS_SINCE: u32 = 158;

/// Target end-to-end latency from a remote transport transition to display on
/// the viewer under normal conditions (`#1250`, `#1296`).
pub const DEFAULT_REMOTE_DISPLAY_TARGET: Duration = Duration::from_secs(1);

/// Default reporting heartbeat interval on `GET /v1/network/topology/events`
/// (`#1250`, `#1296`). Confirms delivery continuity only; never refreshes path
/// validation or peer response ages.
pub const DEFAULT_REMOTE_TOPOLOGY_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);

/// Elapsed silence on a remote topology stream before marking that reporter's
/// retained observation stale and withdrawing live claims (`#1250`, `#1296`).
pub const DEFAULT_REMOTE_TOPOLOGY_STALE_AFTER: Duration = Duration::from_secs(30);

/// Maximum retention from last valid progress (including time before staleness)
/// before stale remote evidence expires and is removed (`#1250`, `#1296`).
pub const DEFAULT_REMOTE_TOPOLOGY_EXPIRE_AFTER: Duration = Duration::from_secs(60);

/// Default per-reporter stagger step when opening initial remote topology
/// subscriptions across multiple connected servers (`#1250`, `#1296`).
pub const DEFAULT_REMOTE_TOPOLOGY_STAGGER_STEP: Duration = Duration::from_millis(50);

/// Default ceiling on total initial-subscription stagger delay across a fleet
/// of reporters so multi-reporter fleets stay within the 1 s remote display
/// target (`#1250`, `#1296`).
pub const DEFAULT_REMOTE_TOPOLOGY_MAX_STAGGER_DELAY: Duration = Duration::from_millis(500);

/// Sustained per-reporter observation traffic budget excluding initial
/// snapshots (`4 KiB/s`; `#1250`, `#1296`).
pub const DEFAULT_REPORTER_BUDGET_BYTES_PER_SEC: u64 = 4 * 1024;

/// Bounded per-reporter burst allowance for coherent updates (`8 KiB`; `#1296`).
pub const DEFAULT_REPORTER_BURST_BYTES: u64 = 8 * 1024;

/// Sustained per-viewer observation traffic budget across all reporters
/// excluding initial snapshots (`32 KiB/s`; `#1250`, `#1296`).
pub const DEFAULT_VIEWER_BUDGET_BYTES_PER_SEC: u64 = 32 * 1024;

/// Bounded per-viewer burst allowance across reporters (`64 KiB`; `#1296`).
pub const DEFAULT_VIEWER_BURST_BYTES: u64 = 64 * 1024;

/// Peer-facing Session API route returning a single filtered topology snapshot
/// of the reporting server's own mutually shared directed pairings. Requires
/// live `network:read` (`PeerCapability::NetworkRead`).
pub const NETWORK_TOPOLOGY_PATH: &str = "/v1/network/topology";

/// Peer-facing Session API SSE route streaming an initial filtered topology
/// snapshot followed by numbered updates whenever the viewer's filtered view
/// changes. Requires live `network:read` (`PeerCapability::NetworkRead`).
pub const NETWORK_TOPOLOGY_EVENTS_PATH: &str = "/v1/network/topology/events";

/// SSE event name for the initial filtered topology snapshot on
/// [`NETWORK_TOPOLOGY_EVENTS_PATH`].
pub const NETWORK_TOPOLOGY_SNAPSHOT_EVENT: &str = "snapshot";

/// SSE event name for a filtered topology change on
/// [`NETWORK_TOPOLOGY_EVENTS_PATH`].
pub const NETWORK_TOPOLOGY_CHANGED_EVENT: &str = "changed";

/// SSE event name for a reporting delivery heartbeat on
/// [`NETWORK_TOPOLOGY_EVENTS_PATH`] (`#1296`). Confirms delivery continuity
/// only; never refreshes path validation or peer response ages.
pub const NETWORK_TOPOLOGY_HEARTBEAT_EVENT: &str = "heartbeat";

/// SSE event name emitted immediately when a viewer's `network:read` access is
/// revoked or paused mid-stream on [`NETWORK_TOPOLOGY_EVENTS_PATH`] (`#1296`).
pub const NETWORK_TOPOLOGY_WITHDRAWN_EVENT: &str = "withdrawn";

/// Loopback-only administration route returning the viewer's current aggregated
/// remote topology reports and reporter coverage (refused to peers).
pub const REMOTE_NETWORK_TOPOLOGY_PATH: &str = "/v1/pairing/network/remote-topology";

/// Loopback-only administration SSE route streaming remote topology reports
/// and reporter coverage while any network map is open (refused to peers).
pub const REMOTE_NETWORK_TOPOLOGY_EVENTS_PATH: &str = "/v1/pairing/network/remote-topology/events";

/// SSE event name for the initial remote topology snapshot on
/// [`REMOTE_NETWORK_TOPOLOGY_EVENTS_PATH`].
pub const REMOTE_NETWORK_TOPOLOGY_SNAPSHOT_EVENT: &str = "snapshot";

/// SSE event name for subsequent remote topology snapshots on
/// [`REMOTE_NETWORK_TOPOLOGY_EVENTS_PATH`].
pub const REMOTE_NETWORK_TOPOLOGY_CHANGED_EVENT: &str = "changed";

/// Direction of a disclosed directed pairing relative to the reporting server
/// (crosses the Pairing wire).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DisclosedDirection {
    /// The reporting server redeemed the other machine's invite
    /// (`Reporter -> Peer`).
    Outgoing,
    /// The other machine enrolled with the reporting server
    /// (`Peer -> Reporter`).
    Incoming,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Coarse connectivity standing of a disclosed directed pairing as observed by
/// the reporting server (crosses the Pairing wire).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DisclosedConnectivity {
    /// At least one authenticated connection is currently open.
    Connected,
    /// Paired and mutually shared, with no connection currently open.
    Idle,
    /// Last observed unavailable or not answering.
    Unavailable,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Connection lifecycle standing disclosed by a reporting server (crosses the
/// Pairing wire; excludes session or work activity per `#1250`).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DisclosedConnectionState {
    /// Open authenticated connection accepting or carrying traffic.
    Active,
    /// Connection retired from new work while finishing existing work until
    /// actual close (visible beside a replacement connection).
    Draining,
    #[default]
    #[serde(other)]
    Unknown,
}

impl DisclosedConnectionState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Draining => "Draining",
            Self::Unknown => "State unknown",
        }
    }
}

/// Transport path kind disclosed by a reporting server (crosses the Pairing
/// wire; `#1296`).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DisclosedPathKind {
    DirectQuic,
    DirectTcp,
    DirectWsl,
    RelayQuic,
    RelayHttp2WebSocket,
    #[default]
    #[serde(other)]
    Unknown,
}

impl From<ServingPathKind> for DisclosedPathKind {
    fn from(kind: ServingPathKind) -> Self {
        match kind {
            ServingPathKind::DirectQuic => Self::DirectQuic,
            ServingPathKind::DirectTcp => Self::DirectTcp,
            ServingPathKind::DirectWsl => Self::DirectWsl,
            ServingPathKind::RelayQuic => Self::RelayQuic,
            ServingPathKind::RelayHttp2WebSocket => Self::RelayHttp2WebSocket,
            ServingPathKind::Unknown => Self::Unknown,
        }
    }
}

impl DisclosedPathKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::DirectQuic => "Direct · QUIC",
            Self::DirectTcp => "Direct · TCP",
            Self::DirectWsl => "Direct · WSL",
            Self::RelayQuic => "Relay · QUIC",
            Self::RelayHttp2WebSocket => "Relay · HTTP/2 over WebSocket",
            Self::Unknown => "Path unknown",
        }
    }

    pub const fn is_relay(self) -> bool {
        matches!(self, Self::RelayQuic | Self::RelayHttp2WebSocket)
    }
}

/// Carrier on one leg of a disclosed relay path (crosses the Pairing wire;
/// `#1296`).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DisclosedRelayLegCarrier {
    Udp,
    WebSocket,
    #[default]
    #[serde(other)]
    Unknown,
}

impl From<RelayLegCarrier> for DisclosedRelayLegCarrier {
    fn from(carrier: RelayLegCarrier) -> Self {
        match carrier {
            RelayLegCarrier::Udp => Self::Udp,
            RelayLegCarrier::WebSocket => Self::WebSocket,
            RelayLegCarrier::Unknown => Self::Unknown,
        }
    }
}

impl DisclosedRelayLegCarrier {
    pub const fn label(self) -> Option<&'static str> {
        match self {
            Self::Udp => Some("UDP"),
            Self::WebSocket => Some("WebSocket"),
            Self::Unknown => None,
        }
    }
}

/// Readiness standing of one backup path on a disclosed connection (crosses the
/// Pairing wire; `#1296`).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DisclosedBackupState {
    Ready,
    AwaitingValidation,
    Unavailable,
    #[default]
    #[serde(other)]
    Unknown,
}

impl From<BackupPathState> for DisclosedBackupState {
    fn from(state: BackupPathState) -> Self {
        match state {
            BackupPathState::Ready => Self::Ready,
            BackupPathState::AwaitingValidation => Self::AwaitingValidation,
            BackupPathState::Unavailable => Self::Unavailable,
        }
    }
}

impl DisclosedBackupState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::AwaitingValidation => "Awaiting validation",
            Self::Unavailable => "Not ready",
            Self::Unknown => "Status unknown",
        }
    }
}

/// Whether backup path evidence on a disclosed connection is complete (crosses
/// the Pairing wire; `#1296`). Only `Complete` with no ready backups warrants
/// `"No backup"`.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DisclosedBackupEvidence {
    Complete,
    #[default]
    #[serde(other)]
    Incomplete,
}

impl From<BackupEvidence> for DisclosedBackupEvidence {
    fn from(evidence: BackupEvidence) -> Self {
        match evidence {
            BackupEvidence::Complete => Self::Complete,
            BackupEvidence::Incomplete => Self::Incomplete,
        }
    }
}

/// Primary transport path instance disclosed for one live connection by the
/// reporting server (crosses the Pairing wire; never contains IP addresses,
/// ports, or interface names).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DisclosedPath {
    /// Reporter-scoped opaque path instance identifier. Preserved when a
    /// backup path is promoted to primary on the same connection.
    pub path_id: String,
    #[serde(default)]
    pub kind: DisclosedPathKind,
    /// Carrier on the reporting server's relay leg, present only where known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporter_leg_carrier: Option<DisclosedRelayLegCarrier>,
    /// Carrier on the remote peer's relay leg, present only where known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_leg_carrier: Option<DisclosedRelayLegCarrier>,
}

impl DisclosedPath {
    pub fn label(&self) -> String {
        let mut parts = vec![self.kind.label().to_owned()];
        if let Some(carrier) = self
            .reporter_leg_carrier
            .and_then(DisclosedRelayLegCarrier::label)
        {
            parts.push(format!("{carrier} on reporter"));
        }
        if let Some(carrier) = self
            .peer_leg_carrier
            .and_then(DisclosedRelayLegCarrier::label)
        {
            parts.push(format!("{carrier} on peer"));
        }
        parts.join(" · ")
    }
}

/// One backup path instance disclosed for a live connection by the reporting
/// server (crosses the Pairing wire; never contains addresses or interfaces).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DisclosedBackupPath {
    /// Reporter-scoped opaque path instance identifier.
    pub path_id: String,
    #[serde(default)]
    pub kind: DisclosedPathKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporter_leg_carrier: Option<DisclosedRelayLegCarrier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_leg_carrier: Option<DisclosedRelayLegCarrier>,
    #[serde(default)]
    pub state: DisclosedBackupState,
}

impl DisclosedBackupPath {
    pub const fn is_ready(&self) -> bool {
        matches!(self.state, DisclosedBackupState::Ready)
    }

    pub fn label(&self) -> String {
        let mut parts = vec![self.kind.label().to_owned()];
        if let Some(carrier) = self
            .reporter_leg_carrier
            .and_then(DisclosedRelayLegCarrier::label)
        {
            parts.push(format!("{carrier} on reporter"));
        }
        if let Some(carrier) = self
            .peer_leg_carrier
            .and_then(DisclosedRelayLegCarrier::label)
        {
            parts.push(format!("{carrier} on peer"));
        }
        parts.join(" · ")
    }
}

/// One live authenticated connection disclosed by a reporting server for a
/// mutually shared directed pairing (crosses the Pairing wire; `#1296`).
///
/// Preserves `connection_id` across a backup-to-primary promotion on the same
/// connection and assigns a fresh `connection_id` on replacement, without
/// leaking credentials, sessions, work activity, addresses, or interfaces.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DisclosedConnection {
    /// Reporter-scoped opaque connection identifier. Preserved across handoff
    /// promotion; replaced on a new/replacement connection.
    pub connection_id: String,
    /// Lifecycle standing (`Active` or `Draining`).
    #[serde(default)]
    pub state: DisclosedConnectionState,
    /// Current primary path instance, or `None` when unobserved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<DisclosedPath>,
    /// Backup/standby paths belonging to this connection, published atomically
    /// with `primary`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backups: Vec<DisclosedBackupPath>,
    /// Whether `backups` represents complete backup evidence for this
    /// connection.
    #[serde(default)]
    pub backup_evidence: DisclosedBackupEvidence,
}

impl DisclosedConnection {
    pub fn primary_label(&self) -> String {
        match &self.primary {
            Some(primary) if primary.kind != DisclosedPathKind::Unknown => primary.label(),
            _ => "Path unknown".to_owned(),
        }
    }

    pub fn ready_backups(&self) -> impl Iterator<Item = &DisclosedBackupPath> {
        self.backups.iter().filter(|b| b.is_ready())
    }

    pub fn backup_summary_label(&self) -> String {
        let ready: Vec<&DisclosedBackupPath> = self.ready_backups().collect();
        if ready.len() == 1 {
            format!("Backup ready · {}", ready[0].label())
        } else if ready.len() > 1 {
            format!("{} backups ready", ready.len())
        } else if self.backup_evidence == DisclosedBackupEvidence::Complete {
            "No backup".to_owned()
        } else {
            "Backup unknown".to_owned()
        }
    }
}

/// One mutually shared directed pairing observed directly by the reporting
/// server (crosses the Pairing wire).
///
/// Contains only the attributed identity, name, direction, coarse connectivity
/// standing, and reporter-owned live connections/paths — never credentials,
/// session activity, work activity, grants, addresses, interfaces, or forwarded
/// third-party reports.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DisclosedRelationship {
    /// Direction from the reporting server's perspective.
    pub direction: DisclosedDirection,
    /// Full 64-char hex identity fingerprint of the other endpoint.
    pub peer_fingerprint: String,
    /// Human-readable name the reporting server knows the other endpoint by.
    pub peer_name: String,
    /// Coarse connectivity standing observed by the reporting server.
    #[serde(default)]
    pub connectivity: DisclosedConnectivity,
    /// Live authenticated connections on this directed pairing with their
    /// primary and validated backup paths (`PROTOCOL_VERSION >= 158`, `#1296`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<DisclosedConnection>,
}

/// Filtered topology snapshot reported by one Server to an authorised
/// `network:read` Peer (crosses the Pairing wire).
///
/// Filtered BEFORE forming identifiers, counts, notifications, or errors:
/// private, unconfirmed, or paused pairings contribute nothing to this payload.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NetworkTopologySnapshot {
    /// Full 64-char hex identity fingerprint of the reporting server.
    pub reporter_fingerprint: String,
    /// Reporting server's own machine name, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporter_name: Option<String>,
    /// Filtered direct pairings of this reporting server where both endpoints
    /// have confirmed sharing agreement and the pairing is not paused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relationships: Vec<DisclosedRelationship>,
}

/// Numbered event emitted on `GET /v1/network/topology/events` (crosses the
/// Pairing wire).
///
/// `seq` is assigned per subscription strictly AFTER filtering and comparing
/// against the last emitted filtered snapshot, so hidden pairings never
/// advance `seq` or emit notifications.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NetworkTopologyEvent {
    /// Monotonically increasing per-subscription sequence number starting at 1.
    pub seq: u64,
    /// Coherent filtered topology snapshot as of `seq`.
    pub snapshot: NetworkTopologySnapshot,
    /// `true` when this reporter is currently pacing or delaying routine
    /// updates to stay within its sustained 4 KiB/s budget (`#1296`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub delayed: bool,
}

/// Reporting delivery heartbeat emitted on `GET /v1/network/topology/events`
/// every 10 s (crosses the Pairing wire; `#1296`).
///
/// Confirms delivery continuity only and carries the latest emitted `seq` so
/// viewers can detect gaps immediately without refreshing any path validation
/// or peer response ages.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NetworkTopologyHeartbeat {
    /// Latest sequence number emitted on this subscription.
    pub seq: u64,
    /// `true` when this reporter is currently delaying routine updates due to
    /// rate budgeting.
    #[serde(default, skip_serializing_if = "is_false")]
    pub delayed: bool,
}

/// Reason a reporting server explicitly withdrew a topology subscription
/// mid-stream (crosses the Pairing wire; `#1296`).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum NetworkTopologyWithdrawalReason {
    AccessRevoked,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Explicit withdrawal event emitted immediately on
/// `GET /v1/network/topology/events` when `network:read` access is revoked or
/// paused mid-stream (crosses the Pairing wire; `#1296`).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NetworkTopologyWithdrawn {
    #[serde(default)]
    pub reason: NetworkTopologyWithdrawalReason,
}

/// Priority class of a filtered topology change for bounded pacing and queue
/// scheduling (`#1250`, `#1296`): withdrawals come first, then handoffs, ahead
/// of routine updates.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum TopologyUpdatePriority {
    Routine = 0,
    Handoff = 1,
    Withdrawal = 2,
}

/// Classifies the difference between two coherent filtered topology snapshots
/// so withdrawals take top priority, followed by handoffs and connection
/// changes, ahead of routine updates (`#1250`, `#1296`).
pub fn classify_topology_change(
    prev: &NetworkTopologySnapshot,
    next: &NetworkTopologySnapshot,
) -> TopologyUpdatePriority {
    use std::collections::HashMap;

    let next_rels: HashMap<(DisclosedDirection, &str), &DisclosedRelationship> = next
        .relationships
        .iter()
        .map(|r| ((r.direction, r.peer_fingerprint.as_str()), r))
        .collect();

    let mut has_handoff = false;

    for prev_rel in &prev.relationships {
        let Some(next_rel) =
            next_rels.get(&(prev_rel.direction, prev_rel.peer_fingerprint.as_str()))
        else {
            // Relationship disappeared (consent withdrawn / paused / removed).
            return TopologyUpdatePriority::Withdrawal;
        };
        let next_conns: HashMap<&str, &DisclosedConnection> = next_rel
            .connections
            .iter()
            .map(|c| (c.connection_id.as_str(), c))
            .collect();
        for prev_conn in &prev_rel.connections {
            let Some(next_conn) = next_conns.get(prev_conn.connection_id.as_str()) else {
                // Live connection closed / withdrawn.
                return TopologyUpdatePriority::Withdrawal;
            };
            // Primary path changed on the same connection (promotion / switch)
            // or lifecycle transitioned (e.g. Active -> Draining).
            if prev_conn.primary != next_conn.primary || prev_conn.state != next_conn.state {
                has_handoff = true;
            }
            // A ready backup lost ready status without being promoted to primary.
            let promoted_path_id = next_conn.primary.as_ref().map(|p| p.path_id.as_str());
            for prev_backup in prev_conn.ready_backups() {
                let still_ready = next_conn
                    .backups
                    .iter()
                    .any(|b| b.path_id == prev_backup.path_id && b.is_ready());
                let promoted = promoted_path_id == Some(prev_backup.path_id.as_str());
                if !still_ready && !promoted {
                    return TopologyUpdatePriority::Withdrawal;
                }
            }
        }
        // Any brand-new live connection (e.g. replacement connection) counts as
        // a handoff-tier transition.
        let prev_conn_ids: std::collections::HashSet<&str> = prev_rel
            .connections
            .iter()
            .map(|c| c.connection_id.as_str())
            .collect();
        if next_rel
            .connections
            .iter()
            .any(|c| !prev_conn_ids.contains(c.connection_id.as_str()))
        {
            has_handoff = true;
        }
    }

    if !has_handoff {
        let prev_rels: HashMap<(DisclosedDirection, &str), &DisclosedRelationship> = prev
            .relationships
            .iter()
            .map(|r| ((r.direction, r.peer_fingerprint.as_str()), r))
            .collect();
        for next_rel in &next.relationships {
            if !prev_rels.contains_key(&(next_rel.direction, next_rel.peer_fingerprint.as_str()))
                && !next_rel.connections.is_empty()
            {
                has_handoff = true;
                break;
            }
        }
    }

    if has_handoff {
        TopologyUpdatePriority::Handoff
    } else {
        TopologyUpdatePriority::Routine
    }
}

/// Coverage standing of one distinct outgoing paired server on the viewer
/// (loopback administration only; never crosses the Pairing wire).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ReporterCoverageState {
    /// Authorised reporter is actively supplying a current filtered snapshot
    /// over an existing outgoing connection.
    Reporting,
    /// Paired server has no currently open outgoing connection (opening the
    /// map never dials or starts recovery).
    #[default]
    NoExistingConnection,
    /// Reporter refused `network:read` (capability not granted or viewer is
    /// paused).
    AccessRestricted,
    /// Reporter runs an older Shaman build that does not serve remote network
    /// topology yet.
    ReporterNeedsUpdate,
    /// This machine runs an older Shaman build than the reporter requires.
    LocalNeedsUpdate,
    /// Paired server is currently unavailable or revoked.
    Unavailable,
    /// Retained observation from this reporter is stale after confirmed loss,
    /// broken continuity, or 30 s silence; expires by 60 s from last valid
    /// progress (`#1296`).
    Stale,
    /// Reporter subscription is staggered or waiting for its initial report
    /// under capacity limits (`#1296`).
    Delayed,
}

/// Coverage entry for one distinct outgoing paired server on the viewer
/// (loopback administration only). Incoming-only peers and discovered machines
/// are excluded from coverage counts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ReporterCoverage {
    /// Full 64-char hex identity fingerprint of the paired server.
    pub reporter_fingerprint: String,
    /// Local alias this viewer uses for the paired server.
    pub reporter_name: String,
    /// Current coverage standing for this paired server.
    pub state: ReporterCoverageState,
    /// Number of currently disclosed relationships from this reporter (`0`
    /// whenever no valid or retained stale report exists).
    #[serde(default)]
    pub disclosed_relationship_count: u32,
    /// `true` when this reporter's retained report is currently stale (`#1296`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub stale: bool,
    /// `true` when updates from this reporter are currently delayed by rate
    /// budgeting or staggering (`#1296`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub delayed: bool,
    /// Elapsed milliseconds since this reporter's last valid stream progress
    /// (`snapshot`, monotonic `changed`, or `heartbeat`), if any (`#1296`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_progress_age_ms: Option<u64>,
    /// Remaining milliseconds before stale retained evidence expires (present
    /// only when `stale == true`; `#1296`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_ms: Option<u64>,
}

/// One authorised reporter's current filtered topology contribution on the
/// viewer (loopback administration only).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoteTopologyReport {
    /// Full 64-char hex identity fingerprint of the reporting server.
    pub reporter_fingerprint: String,
    /// Local alias this viewer uses for the reporting server.
    pub reporter_name: String,
    /// `true` when this retained report is stale (live connection claims have
    /// been withdrawn; `#1296`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub stale: bool,
    /// `true` when updates from this reporter are currently delayed (`#1296`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub delayed: bool,
    /// Elapsed milliseconds since this reporter's last valid progress (`#1296`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_progress_age_ms: Option<u64>,
    /// Filtered relationships currently disclosed by this reporter.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relationships: Vec<DisclosedRelationship>,
}

/// Coherent, revisioned loopback snapshot of authorised remote topology
/// reports and source coverage across this viewer's distinct outgoing paired
/// servers (`GET /v1/pairing/network/remote-topology` and
/// `GET /v1/pairing/network/remote-topology/events`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoteNetworkTopologySnapshot {
    /// Random non-zero per-Server-process epoch so a restarted Server's fresh
    /// revision sequence is accepted immediately while older revisions within
    /// the same epoch are rejected (`#1295`).
    #[serde(default)]
    pub server_epoch: u64,
    /// Monotonically increasing loopback revision for rejecting delayed replies.
    pub revision: u64,
    /// Coverage across every distinct outgoing paired server on this viewer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coverage: Vec<ReporterCoverage>,
    /// Filtered topology reports from currently reporting (or retained stale)
    /// authorised servers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reports: Vec<RemoteTopologyReport>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_disclosed_enum_kinds_fall_back_tolerantly() {
        let direction: DisclosedDirection =
            serde_json::from_str("\"future_direction\"").expect("unknown direction deserializes");
        assert_eq!(direction, DisclosedDirection::Unknown);

        let connectivity: DisclosedConnectivity = serde_json::from_str("\"future_connectivity\"")
            .expect("unknown connectivity deserializes");
        assert_eq!(connectivity, DisclosedConnectivity::Unknown);

        let conn_state: DisclosedConnectionState =
            serde_json::from_str("\"future_state\"").expect("unknown connection state");
        assert_eq!(conn_state, DisclosedConnectionState::Unknown);

        let path_kind: DisclosedPathKind =
            serde_json::from_str("\"future_path\"").expect("unknown path kind");
        assert_eq!(path_kind, DisclosedPathKind::Unknown);

        let leg: DisclosedRelayLegCarrier =
            serde_json::from_str("\"future_carrier\"").expect("unknown leg carrier");
        assert_eq!(leg, DisclosedRelayLegCarrier::Unknown);

        let backup_state: DisclosedBackupState =
            serde_json::from_str("\"future_backup\"").expect("unknown backup state");
        assert_eq!(backup_state, DisclosedBackupState::Unknown);

        let backup_ev: DisclosedBackupEvidence =
            serde_json::from_str("\"future_evidence\"").expect("unknown backup evidence");
        assert_eq!(backup_ev, DisclosedBackupEvidence::Incomplete);

        let withdraw_reason: NetworkTopologyWithdrawalReason =
            serde_json::from_str("\"future_reason\"").expect("unknown withdraw reason");
        assert_eq!(withdraw_reason, NetworkTopologyWithdrawalReason::Unknown);
    }

    #[test]
    fn topology_snapshot_tolerates_extra_fields_and_missing_optional_fields() {
        let json = r#"{
            "reporter_fingerprint": "aaaa",
            "future_field": 123,
            "relationships": [
                {
                    "direction": "outgoing",
                    "peer_fingerprint": "bbbb",
                    "peer_name": "NAS",
                    "future_nested": true
                }
            ]
        }"#;
        let snap: NetworkTopologySnapshot =
            serde_json::from_str(json).expect("tolerant snapshot deserialization");
        assert_eq!(snap.reporter_fingerprint, "aaaa");
        assert_eq!(snap.reporter_name, None);
        assert_eq!(snap.relationships.len(), 1);
        assert_eq!(
            snap.relationships[0].direction,
            DisclosedDirection::Outgoing
        );
        assert_eq!(
            snap.relationships[0].connectivity,
            DisclosedConnectivity::Unknown
        );
        assert!(snap.relationships[0].connections.is_empty());
    }

    #[test]
    fn classify_topology_change_prioritises_withdrawals_then_handoffs_then_routine() {
        let conn_direct_with_backup = DisclosedConnection {
            connection_id: "c-1".to_owned(),
            state: DisclosedConnectionState::Active,
            primary: Some(DisclosedPath {
                path_id: "p-direct".to_owned(),
                kind: DisclosedPathKind::DirectQuic,
                reporter_leg_carrier: None,
                peer_leg_carrier: None,
            }),
            backups: vec![DisclosedBackupPath {
                path_id: "p-relay".to_owned(),
                kind: DisclosedPathKind::RelayQuic,
                reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                peer_leg_carrier: None,
                state: DisclosedBackupState::Ready,
            }],
            backup_evidence: DisclosedBackupEvidence::Complete,
        };
        let base = NetworkTopologySnapshot {
            reporter_fingerprint: "studio".to_owned(),
            reporter_name: Some("Studio".to_owned()),
            relationships: vec![DisclosedRelationship {
                direction: DisclosedDirection::Incoming,
                peer_fingerprint: "iphone".to_owned(),
                peer_name: "iPhone".to_owned(),
                connectivity: DisclosedConnectivity::Connected,
                connections: vec![conn_direct_with_backup],
            }],
        };

        // 1. Atomic promotion (relay backup -> primary on same connection) is Handoff.
        let mut promoted = base.clone();
        promoted.relationships[0].connections[0].primary = Some(DisclosedPath {
            path_id: "p-relay".to_owned(),
            kind: DisclosedPathKind::RelayQuic,
            reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
            peer_leg_carrier: None,
        });
        promoted.relationships[0].connections[0].backups.clear();
        assert_eq!(
            classify_topology_change(&base, &promoted),
            TopologyUpdatePriority::Handoff
        );

        // 2. Relationship removal is Withdrawal (highest priority).
        let withdrawn = NetworkTopologySnapshot {
            reporter_fingerprint: "studio".to_owned(),
            reporter_name: Some("Studio".to_owned()),
            relationships: Vec::new(),
        };
        assert_eq!(
            classify_topology_change(&base, &withdrawn),
            TopologyUpdatePriority::Withdrawal
        );

        // 3. Name-only change is Routine.
        let mut renamed = base.clone();
        renamed.relationships[0].peer_name = "Jake's iPhone".to_owned();
        assert_eq!(
            classify_topology_change(&base, &renamed),
            TopologyUpdatePriority::Routine
        );
    }
}
