//! Authorised remote network topology disclosure and viewer coverage types
//! (Spec #1276 Phase 3, #1249, #1250, #1295, #1296).
//!
//! Two distinct wire boundaries live here:
//!
//! 1. **Pairing wire (`PROTOCOL_VERSION >= 158`, live connections & heartbeats `>= 159`,
//!    latency & history `>= 160`, correlation `>= 161`, on-demand connection details `>= 162`)**:
//!    `GET /v1/network/topology` -> [`NetworkTopologySnapshot`],
//!    `GET /v1/network/topology/events` -> SSE stream of [`NetworkTopologyEvent`],
//!    [`NetworkTopologyHeartbeat`], and [`NetworkTopologyWithdrawn`], and
//!    `POST /v1/network/topology/connection-details` -> [`DisclosedConnectionDetail`]
//!    (fetched strictly on explicit reveal via a temporary viewer/subscription/connection-scoped
//!    opaque reference).
//!    Every enum that crosses the Pairing wire carries an `Unknown` fallback
//!    marked `x-unknown-kinds = "tolerated"` and registered in
//!    `crates/shaman-pairing-wire/src/fallbacks.rs` (ADR-0078).
//!    No credentials, session content, work activity, grants, posture ceilings,
//!    or forwarded third-party reports ever cross this boundary.
//! 2. **Loopback administration wire**:
//!    `GET /v1/pairing/network/remote-topology` -> [`RemoteNetworkTopologySnapshot`],
//!    `GET /v1/pairing/network/remote-topology/events` -> SSE stream of
//!    [`RemoteNetworkTopologySnapshot`], and
//!    `POST /v1/pairing/network/remote-topology/connection-details` ->
//!    [`RemoteConnectionDetailResponse`].
//!    Aggregates this machine's authorised reporters (strictly over existing
//!    outgoing connections) and source coverage for the local desktop/iPhone
//!    viewer. Refused to all peers under ADR-0106 (`/v1/pairing/*`).

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{
    BackupEvidence, BackupPathState, ConnectivityTransitionKind, DEFAULT_LATENCY_HISTORICAL_AFTER,
    PathLatencyReading, RelayLegCarrier, RemoteDiagnosticReason, ServingPathKind,
    format_elapsed_age,
};

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

const fn one_repeat() -> u32 {
    1
}

/// First pairing protocol version serving authorised filtered network topology
/// snapshots and events (`GET /v1/network/topology`,
/// `GET /v1/network/topology/events`; ADR-0078, #1295).
pub const NETWORK_TOPOLOGY_SINCE: u32 = 158;

/// First pairing protocol version adding live connection primary/backup paths,
/// reporting heartbeats, and explicit withdrawal events on
/// `GET /v1/network/topology/events` (ADR-0078, #1296).
pub const NETWORK_TOPOLOGY_LIVE_CONNECTIONS_SINCE: u32 = 159;

/// First pairing protocol version adding permitted path latency readings and
/// permitted recent connectivity changes on `DisclosedRelationship`
/// (ADR-0078, #1299).
pub const NETWORK_TOPOLOGY_LATENCY_AND_HISTORY_SINCE: u32 = 160;

/// Default periodic refresh interval for authorised remote latency readings
/// from existing available evidence (`#1250`, `#1252`, `#1299`). Never triggers
/// probes, wakeups, or viewing demand.
pub const DEFAULT_REMOTE_LATENCY_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// First pairing protocol version carrying an optional TLS-derived opaque
/// connection correlation identifier on [`DisclosedConnection`] so viewers can
/// positively reconcile observations from both endpoints of a directed pairing
/// without matching by time, address, name, or process-local IDs (ADR-0078,
/// #1297).
pub const NETWORK_TOPOLOGY_CORRELATION_SINCE: u32 = 161;

/// RFC 8446 TLS 1.3 exporter label used by both endpoints of an authenticated
/// pairing connection (mTLS HTTP/2 or QUIC) to derive a separate opaque
/// correlation identifier scoped to that directed pairing and authenticated
/// connection lifetime (`#1297`).
///
/// Preserved across QUIC multipath handoffs (same TLS 1.3 session), replaced
/// automatically on reconnect (new TLS 1.3 handshake), never derived from
/// process-local connection counters, and never used as a credential or lookup
/// key.
pub const CONNECTION_CORRELATION_EXPORTER_LABEL: &[u8] =
    b"EXPORTER-shaman-connection-correlation-v1";

/// Formats 16 bytes of TLS 1.3 exporter keying material as a 32-character
/// lowercase hex opaque correlation identifier (`#1297`).
pub fn format_correlation_id(bytes: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// First pairing protocol version adding on-demand revealed connection details
/// via temporary scoped opaque references (`POST /v1/network/topology/connection-details`;
/// ADR-0078, #1298).
pub const NETWORK_TOPOLOGY_DETAILS_SINCE: u32 = 162;

/// Default lifetime of a temporary opaque connection detail reference issued on
/// `GET /v1/network/topology/events` (`#1298`). Expired references are rejected
/// uniformly.
pub const DEFAULT_REMOTE_TOPOLOGY_DETAIL_REF_TTL: Duration = Duration::from_secs(60);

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

/// Peer-facing Session API route revealing identifying network details for one
/// already-disclosed live connection via a temporary viewer/subscription/connection-scoped
/// opaque reference (`#1298`). Requires live `network:read` (`PeerCapability::NetworkRead`).
pub const NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH: &str =
    "/v1/network/topology/connection-details";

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

/// Loopback-only administration route requesting on-demand revealed network
/// details for one currently disclosed remote connection over an existing
/// outgoing connection (refused to peers; `#1298`).
pub const REMOTE_NETWORK_TOPOLOGY_CONNECTION_DETAILS_PATH: &str =
    "/v1/pairing/network/remote-topology/connection-details";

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

/// Availability state of a reporter's end-to-end latency reading on one path
/// (crosses the Pairing wire; `#1252`, `#1299`).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DisclosedLatencyState {
    Measured,
    AwaitingMeasurement,
    Unavailable,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Measured end-to-end round-trip latency for one disclosed path instance
/// (crosses the Pairing wire; `#1252`, `#1299`).
///
/// Only smoothed end-to-end latency and its measurement age cross the wire —
/// never packet loss, traffic byte rates, or session/work activity.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DisclosedLatencyReading {
    #[serde(default)]
    pub state: DisclosedLatencyState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smoothed_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_age_ms: Option<u64>,
}

impl From<PathLatencyReading> for DisclosedLatencyReading {
    fn from(reading: PathLatencyReading) -> Self {
        match reading {
            PathLatencyReading::Measured {
                smoothed_ms,
                sample_age_ms,
            } => Self {
                state: DisclosedLatencyState::Measured,
                smoothed_ms: Some(smoothed_ms),
                sample_age_ms: Some(sample_age_ms),
            },
            PathLatencyReading::AwaitingMeasurement => Self {
                state: DisclosedLatencyState::AwaitingMeasurement,
                smoothed_ms: None,
                sample_age_ms: None,
            },
            PathLatencyReading::Unavailable => Self {
                state: DisclosedLatencyState::Unavailable,
                smoothed_ms: None,
                sample_age_ms: None,
            },
        }
    }
}

impl DisclosedLatencyReading {
    pub const fn measured(smoothed_ms: u64, sample_age_ms: u64) -> Self {
        Self {
            state: DisclosedLatencyState::Measured,
            smoothed_ms: Some(smoothed_ms),
            sample_age_ms: Some(sample_age_ms),
        }
    }

    pub const fn awaiting_measurement() -> Self {
        Self {
            state: DisclosedLatencyState::AwaitingMeasurement,
            smoothed_ms: None,
            sample_age_ms: None,
        }
    }

    pub const fn unavailable() -> Self {
        Self {
            state: DisclosedLatencyState::Unavailable,
            smoothed_ms: None,
            sample_age_ms: None,
        }
    }

    pub const fn is_historical(&self) -> bool {
        match (self.state, self.sample_age_ms) {
            (DisclosedLatencyState::Measured, Some(age_ms)) => {
                age_ms >= DEFAULT_LATENCY_HISTORICAL_AFTER.as_millis() as u64
            }
            _ => false,
        }
    }

    pub fn advance_age_ms(&mut self, delta_ms: u64) {
        if self.state == DisclosedLatencyState::Measured
            && let Some(age) = self.sample_age_ms.as_mut()
        {
            *age = age.saturating_add(delta_ms);
        }
    }

    /// Formats this reading in ordinary sentence case (`#1252`, `#1299`).
    pub fn label(&self) -> String {
        match (self.state, self.smoothed_ms, self.sample_age_ms) {
            (DisclosedLatencyState::Measured, Some(smoothed_ms), Some(sample_age_ms)) => {
                let age = format_elapsed_age(sample_age_ms);
                if self.is_historical() {
                    format!("{smoothed_ms} ms · last measured {age}")
                } else {
                    format!("{smoothed_ms} ms · {age}")
                }
            }
            (DisclosedLatencyState::AwaitingMeasurement, _, _) => "Awaiting measurement".to_owned(),
            (DisclosedLatencyState::Unavailable, _, _) => "Unavailable".to_owned(),
            _ => "Latency unknown".to_owned(),
        }
    }
}

/// Permitted connectivity transition category shared across the Pairing wire
/// (`#1252`, `#1299`). Excludes local-only check completions, socket bind
/// failures, access administration, and compatibility changes.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DisclosedTransitionKind {
    Connected,
    PathChanged,
    BackupReady,
    BackupLost,
    CarrierChanged,
    Fallback,
    UdpSuppressed,
    Interruption,
    Recovered,
    Replaced,
    Disconnected,
    #[default]
    #[serde(other)]
    Unknown,
}

impl DisclosedTransitionKind {
    /// Converts a local [`ConnectivityTransitionKind`] into its permitted
    /// Pairing-wire counterpart, returning `None` for local-only transitions
    /// (checks, access administration, bind failures, compatibility).
    pub const fn from_local(kind: ConnectivityTransitionKind) -> Option<Self> {
        match kind {
            ConnectivityTransitionKind::Connected => Some(Self::Connected),
            ConnectivityTransitionKind::PathChanged => Some(Self::PathChanged),
            ConnectivityTransitionKind::BackupReady => Some(Self::BackupReady),
            ConnectivityTransitionKind::BackupLost => Some(Self::BackupLost),
            ConnectivityTransitionKind::CarrierChanged => Some(Self::CarrierChanged),
            ConnectivityTransitionKind::Fallback => Some(Self::Fallback),
            ConnectivityTransitionKind::UdpSuppressed => Some(Self::UdpSuppressed),
            ConnectivityTransitionKind::Interruption => Some(Self::Interruption),
            ConnectivityTransitionKind::Recovered => Some(Self::Recovered),
            ConnectivityTransitionKind::Replaced => Some(Self::Replaced),
            ConnectivityTransitionKind::Disconnected => Some(Self::Disconnected),
            ConnectivityTransitionKind::CheckCompleted
            | ConnectivityTransitionKind::BindFailed
            | ConnectivityTransitionKind::AccessChanged
            | ConnectivityTransitionKind::Incompatible
            | ConnectivityTransitionKind::Unknown => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Connected => "Connected",
            Self::PathChanged => "Path changed",
            Self::BackupReady => "Backup ready",
            Self::BackupLost => "Backup lost",
            Self::CarrierChanged => "Carrier changed",
            Self::Fallback => "Fallback",
            Self::UdpSuppressed => "Preferring TCP",
            Self::Interruption => "Interrupted",
            Self::Recovered => "Recovered",
            Self::Replaced => "Replaced",
            Self::Disconnected => "Disconnected",
            Self::Unknown => "Event",
        }
    }
}

/// Permitted diagnostic reason category shared across the Pairing wire
/// (`#1252`, `#1299`). Excludes local policy, OS permissions, relay account or
/// login state, identity mismatches, access administration, compatibility, and
/// session refreshes.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DisclosedDiagnosticReason {
    #[default]
    None,
    UdpDidNotAnswer,
    StalePath,
    ValidationFailure,
    Overload,
    CancelledRace,
    RelayUnreachable,
    ListenerClosed,
    NetworkChanged,
    NoNetwork,
    #[serde(other)]
    Unknown,
}

impl DisclosedDiagnosticReason {
    /// Converts a local [`RemoteDiagnosticReason`] into its permitted
    /// Pairing-wire counterpart, redacting local-only, credential, session,
    /// and access-administration reasons to [`Self::None`].
    pub const fn from_local(reason: RemoteDiagnosticReason) -> Self {
        match reason {
            RemoteDiagnosticReason::None => Self::None,
            RemoteDiagnosticReason::UdpDidNotAnswer => Self::UdpDidNotAnswer,
            RemoteDiagnosticReason::StalePath => Self::StalePath,
            RemoteDiagnosticReason::ValidationFailure => Self::ValidationFailure,
            RemoteDiagnosticReason::Overload => Self::Overload,
            RemoteDiagnosticReason::CancelledRace => Self::CancelledRace,
            RemoteDiagnosticReason::RelayUnreachable => Self::RelayUnreachable,
            RemoteDiagnosticReason::ListenerClosed => Self::ListenerClosed,
            RemoteDiagnosticReason::NetworkChanged => Self::NetworkChanged,
            RemoteDiagnosticReason::NoNetwork => Self::NoNetwork,
            RemoteDiagnosticReason::Policy
            | RemoteDiagnosticReason::AbsentSupport
            | RemoteDiagnosticReason::BindFailure
            | RemoteDiagnosticReason::WrongIdentity
            | RemoteDiagnosticReason::LoginNeeded
            | RemoteDiagnosticReason::OtherAccount
            | RemoteDiagnosticReason::LocalNetworkDenied
            | RemoteDiagnosticReason::AccessPaused
            | RemoteDiagnosticReason::Incompatible
            | RemoteDiagnosticReason::SessionRefresh
            | RemoteDiagnosticReason::Unknown => Self::None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::UdpDidNotAnswer => crate::UDP_DID_NOT_ANSWER,
            Self::StalePath => "stale path",
            Self::ValidationFailure => "path validation failed",
            Self::Overload => "server busy",
            Self::CancelledRace => "cancelled race",
            Self::RelayUnreachable => "relay unreachable",
            Self::ListenerClosed => "serving listener closed",
            Self::NetworkChanged => "network changed",
            Self::NoNetwork => "no network",
            Self::Unknown => "connection interrupted",
        }
    }
}

/// One permitted recent connectivity change disclosed by a reporting server
/// for a mutually shared directed pairing (crosses the Pairing wire; `#1252`,
/// `#1299`).
///
/// Contains only permitted transition categories, path kinds, relay carriers,
/// elapsed age, repeat counts, and permitted reason categories — never packet
/// loss, traffic rates, sessions, stream continuity, access administration,
/// addresses, interfaces, or raw sequence numbers that could leak hidden
/// pairings.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DisclosedHistoryEvent {
    /// Stable opaque per-event identifier scoped to the reporting server's
    /// process and pairing lifetime so reconnecting viewers deduplicate events
    /// without learning hidden-pairing counts.
    pub event_id: String,
    /// Subscription-scoped opaque connection identifier (`"c1"`, …) when the
    /// event belongs to a specific connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(default)]
    pub transition: DisclosedTransitionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_path: Option<DisclosedPathKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<DisclosedPathKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carrier: Option<DisclosedRelayLegCarrier>,
    #[serde(default)]
    pub reason: DisclosedDiagnosticReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_connection_id: Option<String>,
    #[serde(default = "one_repeat")]
    pub repeat_count: u32,
    /// Original elapsed age in milliseconds at snapshot time.
    #[serde(default)]
    pub elapsed_ms: u64,
}

impl DisclosedHistoryEvent {
    /// Formats a single concise display line for UI timelines.
    pub fn summary_line(&self) -> String {
        let mut parts = vec![
            format_elapsed_age(self.elapsed_ms),
            self.transition.label().to_owned(),
        ];
        match (self.previous_path, self.path) {
            (Some(prev), Some(next)) if prev != next => {
                parts.push(format!("{} → {}", prev.label(), next.label()));
            }
            (_, Some(path)) => {
                parts.push(path.label().to_owned());
            }
            (Some(prev), None) => {
                parts.push(prev.label().to_owned());
            }
            (None, None) => {}
        }
        if let Some(carrier) = self.carrier.and_then(DisclosedRelayLegCarrier::label) {
            parts.push(carrier.to_owned());
        }
        if self.reason != DisclosedDiagnosticReason::None {
            parts.push(self.reason.label().to_owned());
        }
        if self.repeat_count > 1 {
            parts.push(format!("×{}", self.repeat_count));
        }
        parts.join(" · ")
    }

    /// Formats a strictly anonymous redacted diagnostic line (never includes
    /// names, fingerprints, addresses, interfaces, or raw IDs).
    pub fn format_redacted_line(&self, connection_ref: Option<&str>) -> String {
        let mut parts = vec![format_elapsed_age(self.elapsed_ms)];
        if let Some(conn_ref) = connection_ref {
            parts.push(conn_ref.to_owned());
        }
        parts.push(self.transition.label().to_owned());
        match (self.previous_path, self.path) {
            (Some(prev), Some(next)) if prev != next => {
                parts.push(format!("{} → {}", prev.label(), next.label()));
            }
            (_, Some(path)) => {
                parts.push(path.label().to_owned());
            }
            (Some(prev), None) => {
                parts.push(prev.label().to_owned());
            }
            (None, None) => {}
        }
        if let Some(carrier) = self.carrier.and_then(DisclosedRelayLegCarrier::label) {
            parts.push(carrier.to_owned());
        }
        if self.reason != DisclosedDiagnosticReason::None {
            parts.push(self.reason.label().to_owned());
        }
        if self.repeat_count > 1 {
            parts.push(format!("×{}", self.repeat_count));
        }
        parts.join(" · ")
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
    /// Reporter's measured smoothed end-to-end latency on this primary path
    /// (`PROTOCOL_VERSION >= 159`, `#1299`). `None` when omitted by an older
    /// reporter. Never carries loss, traffic rates, or session activity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency: Option<DisclosedLatencyReading>,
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
    /// Reporter's measured smoothed end-to-end latency on this backup path
    /// (`PROTOCOL_VERSION >= 159`, `#1299`). `None` when omitted by an older
    /// reporter. Never carries loss, traffic rates, or session activity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency: Option<DisclosedLatencyReading>,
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
    /// Separate opaque connection identifier agreed by both endpoints over the
    /// authenticated TLS session (`PROTOCOL_VERSION >= 160`, `#1297`).
    ///
    /// Scoped to one directed pairing and authenticated connection lifetime:
    /// preserved across handoffs, replaced on reconnect, never derived from
    /// process-local IDs, and never used as a credential or lookup key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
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
    /// Temporary opaque reference scoped to this viewer, active SSE
    /// subscription, and already-disclosed live connection, used ONLY on
    /// explicit reveal (`POST /v1/network/topology/connection-details`;
    /// `PROTOCOL_VERSION >= 159`, `#1298`). Omitted on one-shot snapshots and
    /// stripped before leaving the viewer's local topology hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_ref: Option<String>,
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
    /// Permitted recent connectivity changes within the preceding 15 minutes
    /// (`PROTOCOL_VERSION >= 159`, `#1299`), newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_changes: Vec<DisclosedHistoryEvent>,
    /// `true` when earlier events for this relationship were evicted by
    /// retention limits on the reporter (`PROTOCOL_VERSION >= 159`, `#1299`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub history_truncated: bool,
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

/// Refreshed temporary opaque connection detail reference carried on
/// [`NetworkTopologyHeartbeat`] for an already-disclosed live connection on an
/// active subscription (`PROTOCOL_VERSION >= 159`, `#1298`). Renewing
/// references on heartbeats keeps reveal working past the 60 s reference TTL on
/// quiet connections without advancing `seq` or refreshing path ages.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DisclosedConnectionRef {
    #[serde(default)]
    pub direction: DisclosedDirection,
    pub peer_fingerprint: String,
    pub connection_id: String,
    pub detail_ref: String,
}

/// Reporting delivery heartbeat emitted on `GET /v1/network/topology/events`
/// every 10 s (crosses the Pairing wire; `#1296`).
///
/// Confirms delivery continuity only and carries the latest emitted `seq` so
/// viewers can detect gaps immediately without refreshing any path validation
/// or peer response ages. May also carry rotated temporary `detail_refs` for
/// live disclosed connections (`#1298`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NetworkTopologyHeartbeat {
    /// Latest sequence number emitted on this subscription.
    pub seq: u64,
    /// `true` when this reporter is currently delaying routine updates due to
    /// rate budgeting.
    #[serde(default, skip_serializing_if = "is_false")]
    pub delayed: bool,
    /// Rotated temporary opaque connection detail references for still-live
    /// disclosed connections on this active subscription (`#1298`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detail_refs: Vec<DisclosedConnectionRef>,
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

/// Request body for `POST /v1/network/topology/connection-details` (crosses the
/// Pairing wire; `#1298`). Accepts ONLY a temporary opaque reference scoped to
/// the viewer, active SSE subscription, and already-disclosed connection —
/// never an identity, peer fingerprint, or arbitrary lookup key.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DisclosedConnectionDetailRequest {
    pub detail_ref: String,
}

/// Kind of address observed on a revealed remote connection (crosses the
/// Pairing wire; `#1298`).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DisclosedAddressKind {
    Direct,
    Relay,
    #[default]
    #[serde(other)]
    Unknown,
}

impl DisclosedAddressKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Direct => "Direct address",
            Self::Relay => "Relay address",
            Self::Unknown => "Address",
        }
    }
}

/// Attribution of where a reporting server obtained a disclosed address,
/// keeping offered ways strictly separate from live paths (crosses the Pairing
/// wire; `#1249`, `#1298`).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DisclosedAddressSource {
    OfferedWay,
    ObservedEndpoint,
    #[default]
    #[serde(other)]
    Unknown,
}

impl DisclosedAddressSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::OfferedWay => "Offered way",
            Self::ObservedEndpoint => "Observed endpoint",
            Self::Unknown => "Source unknown",
        }
    }
}

/// Coarse local interface kind observed on the reporting server (crosses the
/// Pairing wire; `#1298`).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DisclosedInterfaceKind {
    Wifi,
    Ethernet,
    Other,
    #[default]
    #[serde(other)]
    Unknown,
}

impl DisclosedInterfaceKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Wifi => "Wi-Fi",
            Self::Ethernet => "Ethernet",
            Self::Other => "Network interface",
            Self::Unknown => "Interface kind unknown",
        }
    }
}

/// Category of an attributed optional observation on a revealed remote
/// connection (crosses the Pairing wire; `#1249`, `#1298`).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum DisclosedObservationKind {
    Tailscale,
    LocalDiscovery,
    TransportDiagnostic,
    #[default]
    #[serde(other)]
    Unknown,
}

impl DisclosedObservationKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tailscale => "Tailscale observation",
            Self::LocalDiscovery => "Local discovery observation",
            Self::TransportDiagnostic => "Transport observation",
            Self::Unknown => "Additional observation",
        }
    }
}

/// Primary path details returned on explicit reveal for one disclosed remote
/// connection (crosses the Pairing wire; `#1298`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DisclosedPathDetail {
    pub path_id: String,
    #[serde(default)]
    pub kind: DisclosedPathKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporter_leg_carrier: Option<DisclosedRelayLegCarrier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_leg_carrier: Option<DisclosedRelayLegCarrier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_response_age_ms: Option<u64>,
    #[serde(default)]
    pub latency_state: DisclosedLatencyState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
}

/// Backup path details returned on explicit reveal for one disclosed remote
/// connection (crosses the Pairing wire; `#1298`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DisclosedBackupPathDetail {
    pub path_id: String,
    #[serde(default)]
    pub kind: DisclosedPathKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporter_leg_carrier: Option<DisclosedRelayLegCarrier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_leg_carrier: Option<DisclosedRelayLegCarrier>,
    #[serde(default)]
    pub state: DisclosedBackupState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_validation_age_ms: Option<u64>,
    #[serde(default)]
    pub latency_state: DisclosedLatencyState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
}

/// One available address or relay URL attributed to its source on a revealed
/// remote connection (crosses the Pairing wire; never contains credentials).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DisclosedAddress {
    #[serde(default)]
    pub kind: DisclosedAddressKind,
    pub value: String,
    #[serde(default)]
    pub source: DisclosedAddressSource,
}

/// One local network interface on the reporting server passively associated
/// with this peer (crosses the Pairing wire; `#1298`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DisclosedInterface {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_index: Option<u32>,
    #[serde(default)]
    pub kind: DisclosedInterfaceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// One attributed optional observation on a revealed remote connection (crosses
/// the Pairing wire; `#1249`, `#1298`). Never inferred when unsupported.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DisclosedOptionalObservation {
    #[serde(default)]
    pub kind: DisclosedObservationKind,
    pub attribution: String,
    pub value: String,
}

/// Identifying network details returned ONLY on explicit reveal via
/// `POST /v1/network/topology/connection-details` (crosses the Pairing wire;
/// `#1298`). Excludes credentials, grants, posture ceilings, sessions, work
/// activity, and forwarded third-party reports.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DisclosedConnectionDetail {
    pub reporter_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporter_name: Option<String>,
    #[serde(default)]
    pub direction: DisclosedDirection,
    pub peer_fingerprint: String,
    pub peer_name: String,
    /// Subscription-scoped opaque connection ID (never a process-local ID).
    pub connection_id: String,
    #[serde(default)]
    pub state: DisclosedConnectionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<DisclosedPathDetail>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backups: Vec<DisclosedBackupPathDetail>,
    #[serde(default)]
    pub backup_evidence: DisclosedBackupEvidence,
    /// Available addresses (kept strictly separate from live paths).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<DisclosedAddress>,
    /// Receiving/local interfaces on the reporter where this peer was observed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interfaces: Vec<DisclosedInterface>,
    /// Attributed optional observations (e.g. Tailscale, local discovery,
    /// transport diagnostics). Absent when unsupported or unobserved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observations: Vec<DisclosedOptionalObservation>,
    /// Replacement single-use opaque reference for the same live connection on
    /// the same active subscription, stripped by the viewer's local hub before
    /// returning to the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_detail_ref: Option<String>,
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
            // or lifecycle transitioned (e.g. Active -> Draining). Ignore
            // latency-only refreshes so routine latency updates stay `Routine`
            // and yield to withdrawals and handoffs under budget pressure.
            if !same_primary_path_identity(prev_conn.primary.as_ref(), next_conn.primary.as_ref())
                || prev_conn.state != next_conn.state
            {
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

fn same_primary_path_identity(a: Option<&DisclosedPath>, b: Option<&DisclosedPath>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.path_id == b.path_id
                && a.kind == b.kind
                && a.reporter_leg_carrier == b.reporter_leg_carrier
                && a.peer_leg_carrier == b.peer_leg_carrier
        }
        _ => false,
    }
}

fn same_latency_ignoring_age_drift(
    a: Option<&DisclosedLatencyReading>,
    b: Option<&DisclosedLatencyReading>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.state == b.state
                && a.smoothed_ms == b.smoothed_ms
                && a.is_historical() == b.is_historical()
        }
        _ => false,
    }
}

fn same_history_event_ignoring_age(a: &DisclosedHistoryEvent, b: &DisclosedHistoryEvent) -> bool {
    a.event_id == b.event_id
        && a.connection_id == b.connection_id
        && a.transition == b.transition
        && a.previous_path == b.previous_path
        && a.path == b.path
        && a.carrier == b.carrier
        && a.reason == b.reason
        && a.replacement_connection_id == b.replacement_connection_id
        && a.repeat_count == b.repeat_count
}

/// Compares two filtered topology snapshots while ignoring pure monotonic
/// clock-tick drift in `sample_age_ms` (when `smoothed_ms` and historical
/// standing are unchanged) and `elapsed_ms` on already-disclosed history
/// events.
///
/// This guarantees that unrelated local wakes (such as adding or mutating a
/// private pairing) never advance `seq` or emit spurious SSE events (`#1250`,
/// `#1299`).
pub fn snapshots_structurally_equal(
    a: &NetworkTopologySnapshot,
    b: &NetworkTopologySnapshot,
) -> bool {
    if a.reporter_fingerprint != b.reporter_fingerprint
        || a.reporter_name != b.reporter_name
        || a.relationships.len() != b.relationships.len()
    {
        return false;
    }
    a.relationships
        .iter()
        .zip(&b.relationships)
        .all(|(ra, rb)| {
            ra.direction == rb.direction
                && ra.peer_fingerprint == rb.peer_fingerprint
                && ra.peer_name == rb.peer_name
                && ra.connectivity == rb.connectivity
                && ra.history_truncated == rb.history_truncated
                && ra.connections.len() == rb.connections.len()
                && ra.connections.iter().zip(&rb.connections).all(|(ca, cb)| {
                    ca.connection_id == cb.connection_id
                        && ca.state == cb.state
                        && ca.backup_evidence == cb.backup_evidence
                        && same_primary_path_identity(ca.primary.as_ref(), cb.primary.as_ref())
                        && same_latency_ignoring_age_drift(
                            ca.primary.as_ref().and_then(|p| p.latency.as_ref()),
                            cb.primary.as_ref().and_then(|p| p.latency.as_ref()),
                        )
                        && ca.backups.len() == cb.backups.len()
                        && ca.backups.iter().zip(&cb.backups).all(|(ba, bb)| {
                            ba.path_id == bb.path_id
                                && ba.kind == bb.kind
                                && ba.reporter_leg_carrier == bb.reporter_leg_carrier
                                && ba.peer_leg_carrier == bb.peer_leg_carrier
                                && ba.state == bb.state
                                && same_latency_ignoring_age_drift(
                                    ba.latency.as_ref(),
                                    bb.latency.as_ref(),
                                )
                        })
                })
                && ra.recent_changes.len() == rb.recent_changes.len()
                && ra
                    .recent_changes
                    .iter()
                    .zip(&rb.recent_changes)
                    .all(|(ea, eb)| same_history_event_ignoring_age(ea, eb))
        })
}

/// Returns `true` when `next` carries any measured latency reading (or a
/// changed latency state/value relative to `prev`) that warrants a 5-second
/// routine latency refresh (`#1252`, `#1299`).
pub fn has_latency_refresh_delta(
    prev: &NetworkTopologySnapshot,
    next: &NetworkTopologySnapshot,
) -> bool {
    if !snapshots_structurally_equal(prev, next) {
        return true;
    }
    next.relationships.iter().any(|rel| {
        rel.connections.iter().any(|conn| {
            conn.primary
                .as_ref()
                .and_then(|p| p.latency.as_ref())
                .is_some_and(|l| l.state == DisclosedLatencyState::Measured)
                || conn.backups.iter().any(|b| {
                    b.latency
                        .as_ref()
                        .is_some_and(|l| l.state == DisclosedLatencyState::Measured)
                })
        })
    })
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
    /// `true` when an unrecoverable coverage gap occurred for this reporter
    /// (stream gap, reporter staleness/reconnect, or retention cap eviction;
    /// `#1252`, `#1299`). Missing coverage never implies remote machines
    /// disconnected.
    #[serde(default, skip_serializing_if = "is_false")]
    pub history_gap: bool,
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

/// Loopback-only request asking the local Server's shared topology hub to
/// reveal identifying details for one currently disclosed remote connection
/// (`POST /v1/pairing/network/remote-topology/connection-details`; `#1298`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoteConnectionDetailRequest {
    pub reporter_fingerprint: String,
    pub direction: DisclosedDirection,
    pub peer_fingerprint: String,
    pub connection_id: String,
}

/// Outcome standing for a loopback on-demand remote connection detail reveal
/// (loopback administration only; `#1298`).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RemoteConnectionDetailStatus {
    Loaded,
    ReferenceExpired,
    AccessRestricted,
    ReporterNeedsUpdate,
    LocalNeedsUpdate,
    NoExistingConnection,
    #[default]
    Unavailable,
}

/// Loopback-only response for
/// `POST /v1/pairing/network/remote-topology/connection-details` (`#1298`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoteConnectionDetailResponse {
    #[serde(default)]
    pub status: RemoteConnectionDetailStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<DisclosedConnectionDetail>,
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

        let latency_state: DisclosedLatencyState =
            serde_json::from_str("\"future_latency\"").expect("unknown latency state");
        assert_eq!(latency_state, DisclosedLatencyState::Unknown);

        let transition: DisclosedTransitionKind =
            serde_json::from_str("\"future_transition\"").expect("unknown transition");
        assert_eq!(transition, DisclosedTransitionKind::Unknown);

        let reason: DisclosedDiagnosticReason =
            serde_json::from_str("\"future_diagnostic\"").expect("unknown diagnostic reason");
        assert_eq!(reason, DisclosedDiagnosticReason::Unknown);

        let addr_kind: DisclosedAddressKind =
            serde_json::from_str("\"future_addr_kind\"").expect("unknown address kind");
        assert_eq!(addr_kind, DisclosedAddressKind::Unknown);

        let addr_source: DisclosedAddressSource =
            serde_json::from_str("\"future_addr_source\"").expect("unknown address source");
        assert_eq!(addr_source, DisclosedAddressSource::Unknown);

        let iface_kind: DisclosedInterfaceKind =
            serde_json::from_str("\"future_iface_kind\"").expect("unknown interface kind");
        assert_eq!(iface_kind, DisclosedInterfaceKind::Unknown);

        let obs_kind: DisclosedObservationKind =
            serde_json::from_str("\"future_obs_kind\"").expect("unknown observation kind");
        assert_eq!(obs_kind, DisclosedObservationKind::Unknown);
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
            correlation_id: None,
            state: DisclosedConnectionState::Active,
            primary: Some(DisclosedPath {
                path_id: "p-direct".to_owned(),
                kind: DisclosedPathKind::DirectQuic,
                reporter_leg_carrier: None,
                peer_leg_carrier: None,
                latency: Some(DisclosedLatencyReading::measured(18, 2_000)),
            }),
            backups: vec![DisclosedBackupPath {
                path_id: "p-relay".to_owned(),
                kind: DisclosedPathKind::RelayQuic,
                reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                peer_leg_carrier: None,
                state: DisclosedBackupState::Ready,
                latency: Some(DisclosedLatencyReading::measured(42, 4_000)),
            }],
            backup_evidence: DisclosedBackupEvidence::Complete,
            detail_ref: None,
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
                recent_changes: Vec::new(),
                history_truncated: false,
            }],
        };

        // 1. Atomic promotion (relay backup -> primary on same connection) is Handoff.
        let mut promoted = base.clone();
        promoted.relationships[0].connections[0].primary = Some(DisclosedPath {
            path_id: "p-relay".to_owned(),
            kind: DisclosedPathKind::RelayQuic,
            reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
            peer_leg_carrier: None,
            latency: Some(DisclosedLatencyReading::measured(42, 4_000)),
        });
        promoted.relationships[0].connections[0].backups.clear();
        assert_eq!(
            classify_topology_change(&base, &promoted),
            TopologyUpdatePriority::Handoff
        );

        // 2. Latency-only update on the same primary path is Routine (never Handoff).
        let mut latency_updated = base.clone();
        latency_updated.relationships[0].connections[0]
            .primary
            .as_mut()
            .unwrap()
            .latency = Some(DisclosedLatencyReading::measured(24, 1_000));
        assert_eq!(
            classify_topology_change(&base, &latency_updated),
            TopologyUpdatePriority::Routine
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
