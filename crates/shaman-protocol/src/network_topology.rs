//! Authorised remote network topology disclosure and viewer coverage types
//! (Spec #1276 Phase 3, #1249, #1250, #1295).
//!
//! Two distinct wire boundaries live here:
//!
//! 1. **Pairing wire (`PROTOCOL_VERSION >= 157`)**:
//!    `GET /v1/network/topology` -> [`NetworkTopologySnapshot`] and
//!    `GET /v1/network/topology/events` -> SSE stream of [`NetworkTopologyEvent`].
//!    Every enum that crosses the Pairing wire carries an `Unknown` fallback
//!    marked `x-unknown-kinds = "tolerated"` and registered in
//!    `crates/shaman-pairing-wire/src/fallbacks.rs` (ADR-0078).
//!    No credentials, session content, grants, posture ceilings, addresses, or
//!    forwarded third-party reports ever cross this boundary.
//! 2. **Loopback administration wire**:
//!    `GET /v1/pairing/network/remote-topology` -> [`RemoteNetworkTopologySnapshot`]
//!    and `GET /v1/pairing/network/remote-topology/events` -> SSE stream of
//!    [`RemoteNetworkTopologySnapshot`].
//!    Aggregates this machine's authorised reporters (strictly over existing
//!    outgoing connections) and source coverage for the local desktop/iPhone
//!    viewer. Refused to all peers under ADR-0106 (`/v1/pairing/*`).

use serde::{Deserialize, Serialize};

/// First pairing protocol version serving authorised filtered network topology
/// snapshots and events (`GET /v1/network/topology`,
/// `GET /v1/network/topology/events`; ADR-0078, #1295).
pub const NETWORK_TOPOLOGY_SINCE: u32 = 157;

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

/// One mutually shared directed pairing observed directly by the reporting
/// server (crosses the Pairing wire).
///
/// Contains only the attributed identity, name, direction, and coarse
/// connectivity standing — never credentials, session activity, grants,
/// addresses, or forwarded third-party reports.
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
    /// Paired server is currently unavailable, revoked, or its stream ended.
    Unavailable,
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
    /// whenever `state != Reporting`).
    #[serde(default)]
    pub disclosed_relationship_count: u32,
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
    /// Filtered topology reports from currently reporting authorised servers.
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
    }
}
