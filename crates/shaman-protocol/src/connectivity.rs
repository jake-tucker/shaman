//! Shared connectivity diagnostics, per-peer serving paths, bind status,
//! interruption thresholds, and bounded redacted history across CLI, TUI,
//! desktop, and iPhone clients (Spec #1168 Phase 2, ADRs 0121, 0123, 0124,
//! #1190).
//!
//! All types in this module are local/loopback administration or in-memory
//! client presentation types — none of them cross the held Pairing wire.
//!
//! Invariants:
//! - Bounded redacted history is strictly memory-only, capped at 15 minutes
//!   retention, 32 events per remote, and 512 events total.
//! - Redacted history entries and copy outputs NEVER contain remote/peer/host
//!   names, IP addresses, hostnames, relay URLs, fingerprints, stable IDs,
//!   invites, discovery secrets/nonces/tags, tokens, credentials, personal
//!   file paths, or raw error strings that could embed them.
//! - User-facing labels use ordinary English sentence case and never guess why
//!   UDP failed (`"UDP didn't answer"` rather than blaming a firewall).

use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use serde::{Deserialize, Serialize};

/// Default elapsed time without usable progress before showing a subdued
/// `"Reconnecting"` indication (ADR-0123, ADR-0124).
pub const DEFAULT_RECONNECTING_AFTER: Duration = Duration::from_secs(1);

/// Default elapsed time without a usable connection before showing
/// `"Unreachable"` (ADR-0123, ADR-0124).
pub const DEFAULT_UNREACHABLE_AFTER: Duration = Duration::from_secs(3);

/// Default silence window (including 10 s keepalives) for a single stalled
/// session stream on an otherwise working connection before showing
/// `"Refreshing session"` (ADR-0123, ADR-0124).
pub const DEFAULT_SESSION_REFRESH_AFTER: Duration = Duration::from_secs(30);

/// Target end-to-end latency from a local transport transition to visible
/// display on desktop (`#1248`, `#1280`).
pub const DEFAULT_LOCAL_DISPLAY_TARGET: Duration = Duration::from_millis(250);

/// Local loopback SSE delivery heartbeat interval (`#1248`, `#1280`).
/// Confirms stream continuity only; says nothing about any peer and never
/// refreshes primary or backup evidence ages.
pub const DEFAULT_LOCAL_STREAM_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);

/// Elapsed time without local stream progress (snapshot, update, or delivery
/// heartbeat) before live observations are marked temporarily stale (`#1248`,
/// `#1280`).
pub const DEFAULT_LOCAL_STREAM_STALE_AFTER: Duration = Duration::from_secs(30);

/// Elapsed time without a fresh RTT sample before a measured latency reading
/// is presented as historical (e.g. `"24 ms · last measured 42s ago"`,
/// `#1252`, `#1282`).
pub const DEFAULT_LATENCY_HISTORICAL_AFTER: Duration = Duration::from_secs(30);

/// Minimum eligible non-probe packets sent on a QUIC path within the rolling
/// 30-second sending-path window before displaying an estimated loss percentage
/// (`#1252`, `#1282`).
pub const MIN_ELIGIBLE_LOSS_PACKETS: u64 = 100;

/// Shared local performance sampler cadence across visible desktop map windows
/// (`#1252`, `#1282`).
pub const DEFAULT_LOCAL_PERFORMANCE_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// Default bounded periodic cadence for passive local Tailscale status
/// collection, shared independently of network map visibility (`#1288`).
pub const DEFAULT_TAILSCALE_REFRESH_INTERVAL: Duration = Duration::from_secs(10);

/// Default freshness window for a local Tailscale status sample before derived
/// address matches are treated as stale and cleared (`#1288`).
pub const DEFAULT_TAILSCALE_SAMPLE_TTL: Duration = Duration::from_secs(30);

/// Maximum in-memory retention window for connectivity history entries
/// (ADR-0124, #1163: 15 minutes).
pub const CONNECTIVITY_HISTORY_TTL: Duration = Duration::from_secs(15 * 60);

/// Maximum retained connectivity history entries per paired remote (ADR-0124,
/// #1163: 32).
pub const MAX_HISTORY_EVENTS_PER_REMOTE: usize = 32;

/// Maximum retained connectivity history entries across all remotes (ADR-0124,
/// #1163: 512).
pub const MAX_HISTORY_EVENTS_TOTAL: usize = 512;

/// Canonical UDP timeout phrasing (ADR-0124, #1163): states the observation
/// without guessing whether a firewall, NAT, or router caused it.
pub const UDP_DID_NOT_ANSWER: &str = "UDP didn't answer";

/// Core-owned sentence shown when no connectivity transitions were recorded in
/// the last 15 minutes (shared across CLI, TUI, desktop, and iPhone).
pub const EMPTY_CONNECTIVITY_HISTORY_MESSAGE: &str =
    "No connectivity transitions recorded in the last 15 minutes.";

/// Guidance shown when a paired server's direct listener is closed on the
/// serving machine (ordinary English capitalization, ADR-0124, #1163).
pub const LISTENER_CLOSED_REMEDY: &str = "Direct connections are turned off on that server. \
    Enable direct connections in serving settings there to reach it directly.";

/// Transport path carrying a paired connection, shown in sentence case
/// (ADR-0124, #1163).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ServingPathKind {
    DirectQuic,
    DirectTcp,
    DirectWsl,
    RelayQuic,
    RelayHttp2WebSocket,
    #[serde(other)]
    Unknown,
}

impl ServingPathKind {
    /// Human-readable label in ordinary sentence case (ADR-0124).
    pub const fn label(self) -> &'static str {
        match self {
            Self::DirectQuic => "Direct · QUIC",
            Self::DirectTcp => "Direct · TCP",
            Self::DirectWsl => "Direct · WSL",
            Self::RelayQuic => "Relay · QUIC",
            Self::RelayHttp2WebSocket => "Relay · HTTP/2 over WebSocket",
            Self::Unknown => "Connected",
        }
    }

    pub const fn is_direct(self) -> bool {
        matches!(self, Self::DirectQuic | Self::DirectTcp | Self::DirectWsl)
    }

    pub const fn is_relay(self) -> bool {
        matches!(self, Self::RelayQuic | Self::RelayHttp2WebSocket)
    }
}

/// Carrier used on one leg of a relay path, shown ONLY where known (ADR-0124).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RelayLegCarrier {
    Udp,
    WebSocket,
    #[serde(other)]
    Unknown,
}

impl RelayLegCarrier {
    pub const fn label(self) -> Option<&'static str> {
        match self {
            Self::Udp => Some("UDP"),
            Self::WebSocket => Some("WebSocket"),
            Self::Unknown => None,
        }
    }
}

/// One active serving path observed for an enrolled peer on the Serving Server
/// (local administration only; never crosses the Pairing wire).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PeerActivePath {
    pub kind: ServingPathKind,
    /// Number of currently open connections for this peer on this path kind.
    #[serde(default = "one_connection")]
    pub connections: u32,
    /// Carrier on this machine's relay leg, present ONLY where known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub this_device_carrier: Option<RelayLegCarrier>,
    /// Carrier on the remote peer's relay leg, present ONLY where known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_carrier: Option<RelayLegCarrier>,
}

const fn one_connection() -> u32 {
    1
}

impl PeerActivePath {
    pub const fn new(kind: ServingPathKind, connections: u32) -> Self {
        Self {
            kind,
            connections,
            this_device_carrier: None,
            remote_carrier: None,
        }
    }

    /// Formats this active path in ordinary sentence case, naming overlapping
    /// connection counts and known relay leg carriers without guessing.
    pub fn label(&self) -> String {
        let mut parts = vec![self.kind.label().to_owned()];
        if self.connections > 1 {
            parts.push(format!("{} connections", self.connections));
        }
        if let Some(carrier) = self.this_device_carrier.and_then(RelayLegCarrier::label) {
            parts.push(format!("{carrier} on this device"));
        }
        if let Some(carrier) = self.remote_carrier.and_then(RelayLegCarrier::label) {
            parts.push(format!("{carrier} on remote"));
        }
        parts.join(" · ")
    }
}

/// Passive status of the Serving Server's direct UDP listener bound alongside
/// TCP (local administration only).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UdpBindStatus {
    /// Direct listener or Serving is off.
    #[default]
    Off,
    /// Direct UDP listener is open and accepting direct HTTP/3 connections.
    Open {
        address: SocketAddr,
        tcp_port: u16,
        /// `true` when pinned via `serving.udpPort`.
        #[serde(default)]
        explicit: bool,
        /// `true` when automatic selection fell back to an OS-assigned UDP port
        /// because the TCP port was unavailable on UDP.
        #[serde(default)]
        os_assigned_fallback: bool,
    },
    /// Direct UDP bind failed while TCP stayed open; no QUIC port is offered.
    Failed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_port: Option<u16>,
        reason: String,
    },
}

impl UdpBindStatus {
    pub fn port(&self) -> Option<u16> {
        match self {
            Self::Open { address, .. } => Some(address.port()),
            Self::Off | Self::Failed { .. } => None,
        }
    }

    /// Concise passive sentence describing the actual UDP listener state.
    pub fn words(&self) -> String {
        match self {
            Self::Off => "off".to_owned(),
            Self::Open {
                address,
                tcp_port,
                explicit: true,
                ..
            } => format!("listening on UDP {address} (fixed port; TCP {tcp_port})"),
            Self::Open {
                address,
                tcp_port,
                explicit: false,
                os_assigned_fallback: true,
            } => format!("listening on UDP {address} (OS-assigned fallback; TCP {tcp_port})"),
            Self::Open {
                address,
                tcp_port,
                explicit: false,
                os_assigned_fallback: false,
            } if address.port() == *tcp_port => {
                format!("listening on UDP {address} (matches TCP port)")
            }
            Self::Open { address, .. } => format!("listening on UDP {address}"),
            Self::Failed {
                requested_port: Some(port),
                reason,
            } => format!("failed to bind fixed UDP port {port}: {reason} (TCP remains available)"),
            Self::Failed {
                requested_port: None,
                reason,
            } => format!("failed to bind UDP: {reason} (TCP remains available)"),
        }
    }
}

/// Advisory port-forwarding diagnostic exposed by the local Serving Server
/// (ADR-0124; never alters router settings).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServingForwardingWarning {
    ExternalTcpWithoutUdp {
        endpoint: String,
    },
    UnfixedLocalUdpPort {
        tcp_port: u16,
        udp_port: u16,
        os_assigned_fallback: bool,
    },
    ExplicitUdpBindFailed {
        requested_port: u16,
        reason: String,
    },
}

impl ServingForwardingWarning {
    pub fn message(&self) -> String {
        match self {
            Self::ExternalTcpWithoutUdp { endpoint } => format!(
                "{endpoint} specifies an explicit external TCP port without an external UDP port; \
                 clients will use TCP unless UDP forwarding is configured and supplied explicitly."
            ),
            Self::UnfixedLocalUdpPort {
                tcp_port,
                udp_port,
                os_assigned_fallback: true,
            } => format!(
                "UDP fell back to OS-assigned port {udp_port} (TCP is {tcp_port}); set \
                 serving.udpPort if you forward a fixed UDP port on your router."
            ),
            Self::UnfixedLocalUdpPort {
                tcp_port,
                udp_port,
                os_assigned_fallback: false,
            } => format!(
                "UDP is using automatic port {udp_port} (matching TCP {tcp_port}); set \
                 serving.udpPort if router forwarding requires a fixed local UDP port."
            ),
            Self::ExplicitUdpBindFailed {
                requested_port,
                reason,
            } => format!(
                "Fixed serving.udpPort {requested_port} could not bind ({reason}); TCP remains \
                 open with no QUIC port advertised."
            ),
        }
    }
}

/// Typed, public-safe reason category for connectivity fallback, suppression,
/// interruption, and redacted history (ADR-0124, #1163).
///
/// Strictly free of raw error strings, hostnames, IPs, names, fingerprints,
/// discovery material, or credentials.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RemoteDiagnosticReason {
    #[default]
    None,
    /// No UDP reply arrived in time (`"UDP didn't answer"` — never blames a
    /// firewall).
    UdpDidNotAnswer,
    /// Local policy prevented the path (HTTP proxy, Low Data Mode, interface
    /// confinement unavailable, ineligible address).
    Policy,
    /// Serving server does not advertise direct HTTP/3 support or no UDP port
    /// was offered.
    AbsentSupport,
    /// Local UDP socket failed to bind.
    BindFailure,
    /// Previously working path went stale or lost progress.
    StalePath,
    /// Path validation failed or timed out.
    ValidationFailure,
    /// Serving server shed or refused the attempt due to load/capacity.
    Overload,
    /// Attempt was cancelled because another path won the race or superseded it.
    CancelledRace,
    /// Endpoint answered TLS with a different server identity pin (attempt
    /// failed locally; saved pairing intact).
    WrongIdentity,
    /// Relay requires a login on this device.
    LoginNeeded,
    /// Relay is logged in under another account than the remote.
    OtherAccount,
    /// Relay did not answer.
    RelayUnreachable,
    /// Direct listener is closed on the serving machine.
    ListenerClosed,
    /// OS denied local network permission.
    LocalNetworkDenied,
    /// Access is paused on the serving server while the connection can remain up.
    AccessPaused,
    /// Pairing requires updating Shaman on one side (never says "version" or
    /// "floor").
    Incompatible,
    /// Network interface, route, VPN, or address family changed.
    NetworkChanged,
    /// Single session stream stalled and refreshed from a fresh snapshot.
    SessionRefresh,
    /// Device currently has no network path.
    NoNetwork,
    #[serde(other)]
    Unknown,
}

impl RemoteDiagnosticReason {
    /// Ordinary sentence-case wording for details and redacted history.
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::UdpDidNotAnswer => UDP_DID_NOT_ANSWER,
            Self::Policy => "local policy restriction",
            Self::AbsentSupport => "direct HTTP/3 not advertised",
            Self::BindFailure => "UDP bind failed",
            Self::StalePath => "stale path",
            Self::ValidationFailure => "path validation failed",
            Self::Overload => "server busy",
            Self::CancelledRace => "cancelled race",
            Self::WrongIdentity => "wrong server identity",
            Self::LoginNeeded => "relay login needed",
            Self::OtherAccount => "relay under another account",
            Self::RelayUnreachable => "relay unreachable",
            Self::ListenerClosed => "serving listener closed",
            Self::LocalNetworkDenied => "local network access denied",
            Self::AccessPaused => "access paused",
            Self::Incompatible => "update needed",
            Self::NetworkChanged => "network changed",
            Self::SessionRefresh => "session refreshed",
            Self::NoNetwork => "no network",
            Self::Unknown => "connection interrupted",
        }
    }

    /// Detailed explanation shown inside connection details when UDP fallback
    /// or suppression is active.
    pub const fn detail_note(self) -> Option<&'static str> {
        match self {
            Self::UdpDidNotAnswer => Some(
                "UDP didn't answer; using TCP fallback for this destination on the current network.",
            ),
            Self::Policy => Some("Direct UDP was skipped due to local connection policy."),
            Self::AbsentSupport => {
                Some("Direct HTTP/3 is not currently advertised by this server; using TCP.")
            }
            Self::BindFailure => Some("Could not open a local UDP socket; using TCP fallback."),
            Self::StalePath => Some("Previous path stopped answering; revalidating routes."),
            Self::ValidationFailure => Some("Replacement path did not finish validation in time."),
            Self::Overload => {
                Some("Server was busy during handshake; retrying without blaming UDP.")
            }
            Self::CancelledRace => Some("Another path answered first."),
            Self::ListenerClosed => Some(LISTENER_CLOSED_REMEDY),
            _ => None,
        }
    }
}

/// Significant transition recorded in bounded redacted connectivity history
/// (ADR-0124, #1163, #1252, #1281).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ConnectivityTransitionKind {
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
    CheckCompleted,
    BindFailed,
    AccessChanged,
    Incompatible,
    Disconnected,
    #[default]
    #[serde(other)]
    Unknown,
}

impl ConnectivityTransitionKind {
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
            Self::CheckCompleted => "Check completed",
            Self::BindFailed => "Bind failed",
            Self::AccessChanged => "Access changed",
            Self::Incompatible => "Update needed",
            Self::Disconnected => "Disconnected",
            Self::Unknown => "Event",
        }
    }
}

/// One active connection entry shown in remote connection details,
/// distinguishing overlapping connections rather than collapsing to one guess
/// (ADR-0124, #1163).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ActiveConnectionDetail {
    pub path: ServingPathKind,
    #[serde(default = "one_connection")]
    pub connections: u32,
    #[serde(default)]
    pub carrying_selected_work: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub this_device_carrier: Option<RelayLegCarrier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_carrier: Option<RelayLegCarrier>,
}

impl ActiveConnectionDetail {
    pub fn label(&self) -> String {
        let mut parts = vec![self.path.label().to_owned()];
        if self.connections > 1 {
            parts.push(format!("{} connections", self.connections));
        }
        if self.carrying_selected_work {
            parts.push("carrying selected work".to_owned());
        }
        if let Some(carrier) = self.this_device_carrier.and_then(RelayLegCarrier::label) {
            parts.push(format!("{carrier} on this device"));
        }
        if let Some(carrier) = self.remote_carrier.and_then(RelayLegCarrier::label) {
            parts.push(format!("{carrier} on remote"));
        }
        if self.path == ServingPathKind::RelayQuic {
            if self
                .this_device_carrier
                .and_then(RelayLegCarrier::label)
                .is_none()
            {
                parts.push("This device: Unknown".into());
            }
            if self
                .remote_carrier
                .and_then(RelayLegCarrier::label)
                .is_none()
            {
                parts.push("Remote: Unknown".into());
            }
        }
        parts.join(" · ")
    }
}

/// An in-progress attempt displayed separately from active connections and
/// offered ways (ADR-0124).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoteAttemptDetail {
    pub label: String,
}

/// One redacted connectivity history record safe for UI display and clipboard
/// copy (never contains names, addresses, fingerprints, IDs, invites,
/// discovery data, secrets, credentials, or raw error text; ADR-0124, `#1252`,
/// `#1281`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RedactedHistoryEntry {
    /// Monotonic per-process sequence number for stable timeline selection and
    /// unambiguous chronological ordering (`#1281`).
    #[serde(default)]
    pub sequence: u64,
    /// Ephemeral anonymous per-process remote slot (`1`, `2`, …); never a name,
    /// hostname, IP, fingerprint, or stable identifier.
    pub remote_slot: u32,
    /// Process-local opaque connection ID (e.g. `"conn-out-1"`), or `None` for
    /// pairing-level local events (checks, access, compatibility, bind).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    /// Ephemeral anonymous per-process connection slot (`1`, `2`, …) used in
    /// redacted plain-text copy (`"conn-1"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_slot: Option<u32>,
    /// Direction of the pairing this event belongs to, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<ConnectionDirection>,
    pub transition: ConnectivityTransitionKind,
    /// Previous path kind before a path change, fallback, or replacement, when
    /// known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_path: Option<ServingPathKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<ServingPathKind>,
    /// Local relay leg carrier when relevant (e.g. `CarrierChanged`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carrier: Option<RelayLegCarrier>,
    #[serde(default)]
    pub reason: RemoteDiagnosticReason,
    /// Process-local opaque ID of the replacement connection when
    /// `transition == Replaced`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_connection_id: Option<String>,
    pub repeat_count: u32,
    /// Age of the latest occurrence in milliseconds at snapshot time.
    pub elapsed_ms: u64,
}

impl RedactedHistoryEntry {
    /// Formats this redacted entry as a single anonymous, public-safe line.
    pub fn format_line(&self) -> String {
        let mut parts = vec![
            format_elapsed_age(self.elapsed_ms),
            format!("remote-{}", self.remote_slot),
        ];
        if let Some(conn_slot) = self.connection_slot {
            parts.push(format!("conn-{conn_slot}"));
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
        if let Some(carrier) = self.carrier.and_then(RelayLegCarrier::label) {
            parts.push(carrier.to_owned());
        }
        if self.reason != RemoteDiagnosticReason::None {
            parts.push(self.reason.label().to_owned());
        }
        if self.repeat_count > 1 {
            parts.push(format!("×{}", self.repeat_count));
        }
        parts.join(" · ")
    }
}

/// Formats an age in milliseconds as a concise human-readable relative string
/// (e.g. `"just now"`, `"12s ago"`, `"4m ago"`).
pub fn format_elapsed_age(elapsed_ms: u64) -> String {
    let secs = elapsed_ms / 1000;
    if secs == 0 {
        "just now".to_owned()
    } else if secs < 60 {
        format!("{secs}s ago")
    } else {
        let mins = secs / 60;
        let rem_secs = secs % 60;
        if rem_secs == 0 {
            format!("{mins}m ago")
        } else {
            format!("{mins}m {rem_secs}s ago")
        }
    }
}

/// Formats an explicit `Check connectivity` age label (e.g. `"Checked 15s ago"`).
pub fn format_check_age(age_ms: u64) -> String {
    format!("Checked {}", format_elapsed_age(age_ms))
}

/// Formats a transport byte rate in ordinary units (`B/s`, `KiB/s`, `MiB/s`,
/// `GiB/s`).
pub fn format_bytes_per_sec(bytes_per_sec: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes_per_sec < KIB {
        format!("{bytes_per_sec} B/s")
    } else if bytes_per_sec < MIB {
        let tenths = (u128::from(bytes_per_sec) * 10 + u128::from(KIB / 2)) / u128::from(KIB);
        format!("{}.{} KiB/s", tenths / 10, tenths % 10)
    } else if bytes_per_sec < GIB {
        let tenths = (u128::from(bytes_per_sec) * 10 + u128::from(MIB / 2)) / u128::from(MIB);
        format!("{}.{} MiB/s", tenths / 10, tenths % 10)
    } else {
        let tenths = (u128::from(bytes_per_sec) * 10 + u128::from(GIB / 2)) / u128::from(GIB);
        format!("{}.{} GiB/s", tenths / 10, tenths % 10)
    }
}

/// Measured end-to-end round-trip latency for one path instance (`#1252`,
/// `#1282`).
///
/// Only actual smoothed transport samples are represented as
/// [`Self::Measured`]. Initial QUIC RTT estimates remain
/// [`Self::AwaitingMeasurement`], non-QUIC paths that cannot supply peer RTT
/// report [`Self::Unavailable`], and readings older than 30 s are labelled
/// historical (`"24 ms · last measured 42s ago"`).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PathLatencyReading {
    /// Actual smoothed end-to-end RTT sample with its elapsed age in
    /// milliseconds.
    Measured {
        smoothed_ms: u64,
        sample_age_ms: u64,
    },
    /// Path supports end-to-end RTT measurement (e.g. QUIC) but has not yet
    /// recorded an actual sample, or its prior sample was withdrawn on
    /// invalidation (wake, roam, or path change).
    AwaitingMeasurement,
    /// Transport does not supply an end-to-end peer RTT measurement (e.g.
    /// HTTP/2 over TCP, WSL, or WebSocket).
    #[default]
    #[serde(other)]
    Unavailable,
}

impl PathLatencyReading {
    /// Whether this reading is a measured sample whose age has crossed the
    /// 30-second historical threshold.
    pub const fn is_historical(&self) -> bool {
        match self {
            Self::Measured { sample_age_ms, .. } => {
                *sample_age_ms >= DEFAULT_LATENCY_HISTORICAL_AFTER.as_millis() as u64
            }
            Self::AwaitingMeasurement | Self::Unavailable => false,
        }
    }

    /// Advances the elapsed age of a measured sample by `delta_ms`.
    pub fn advance_age_ms(&mut self, delta_ms: u64) {
        if let Self::Measured { sample_age_ms, .. } = self {
            *sample_age_ms = sample_age_ms.saturating_add(delta_ms);
        }
    }

    /// Formats this reading in ordinary sentence case (`#1252`).
    pub fn label(&self) -> String {
        match self {
            Self::Measured {
                smoothed_ms,
                sample_age_ms,
            } => {
                let age = format_elapsed_age(*sample_age_ms);
                if self.is_historical() {
                    format!("{smoothed_ms} ms · last measured {age}")
                } else {
                    format!("{smoothed_ms} ms · {age}")
                }
            }
            Self::AwaitingMeasurement => "Awaiting measurement".to_owned(),
            Self::Unavailable => "Unavailable".to_owned(),
        }
    }
}

/// Estimated sending-path packet loss over a rolling 30-second QUIC window
/// (`#1252`, `#1282`). Local expanded details only.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PathLossReading {
    /// Reliable loss percentage over the rolling 30 s window with at least
    /// [`MIN_ELIGIBLE_LOSS_PACKETS`] (100) eligible non-probe sent packets.
    Measured {
        lost_packets: u64,
        eligible_sent_packets: u64,
    },
    /// Sending QUIC path has fewer than 100 eligible non-probe packets in the
    /// rolling 30 s window (withholds unreliable percentages).
    InsufficientTraffic {
        #[serde(default)]
        eligible_sent_packets: u64,
    },
    /// Transport does not support reliable per-path loss attribution (e.g.
    /// HTTP/2 over TCP, WSL, or WebSocket, or withdrawn on invalidation).
    #[default]
    #[serde(other)]
    Unavailable,
}

impl PathLossReading {
    /// Builds a loss reading from rolling 30-second QUIC window counts,
    /// withholding percentages whenever `eligible_sent_packets < 100`.
    pub const fn from_quic_window(eligible_sent_packets: u64, lost_packets: u64) -> Self {
        if eligible_sent_packets < MIN_ELIGIBLE_LOSS_PACKETS {
            Self::InsufficientTraffic {
                eligible_sent_packets,
            }
        } else {
            let clamped = if lost_packets > eligible_sent_packets {
                eligible_sent_packets
            } else {
                lost_packets
            };
            Self::Measured {
                lost_packets: clamped,
                eligible_sent_packets,
            }
        }
    }

    /// Formats this reading in ordinary sentence case, keeping measured zero
    /// (`"0.0% ..."`) distinct from `"Insufficient traffic"` and
    /// `"Unavailable"`.
    pub fn label(&self) -> String {
        match self {
            Self::Measured {
                lost_packets,
                eligible_sent_packets,
            } if *eligible_sent_packets >= MIN_ELIGIBLE_LOSS_PACKETS => {
                let sent = u128::from(*eligible_sent_packets);
                let lost = u128::from((*lost_packets).min(*eligible_sent_packets));
                let tenths = (lost * 1000 + sent / 2) / sent;
                format!(
                    "{}.{}% ({lost_packets}/{eligible_sent_packets} packets · 30s)",
                    tenths / 10,
                    tenths % 10
                )
            }
            Self::Measured {
                eligible_sent_packets,
                ..
            }
            | Self::InsufficientTraffic {
                eligible_sent_packets,
            } => {
                let _ = eligible_sent_packets;
                "Insufficient traffic".to_owned()
            }
            Self::Unavailable => "Unavailable".to_owned(),
        }
    }
}

/// Raw cumulative local transport byte counters observed on a live path
/// (`#1252`, `#1282`). Control packets may contribute; never used to infer
/// session activity.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TransportByteCounters {
    pub bytes_sent: u64,
    pub bytes_received: u64,
    /// Server-side monotonic sample timestamp in milliseconds since Server
    /// start when these counters were read (`#1252`, `#1282`).
    #[serde(default)]
    pub sampled_at_ms: u64,
}

/// Local send and receive transport byte rates computed from counter
/// differences over actual elapsed time (`#1252`, `#1282`). Local expanded
/// details only.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TrafficRateReading {
    /// Measured transport send and receive rates in bytes per second over a
    /// valid elapsed interval.
    Measured {
        send_bytes_per_sec: u64,
        recv_bytes_per_sec: u64,
    },
    /// Transport exposes byte counters; waiting for a valid elapsed interval
    /// (first sample, or restarted after path/carrier change, counter reset,
    /// gap, or reopening from hidden).
    AwaitingMeasurement,
    /// Transport does not expose local byte counters.
    #[default]
    #[serde(other)]
    Unavailable,
}

impl TrafficRateReading {
    pub fn label(&self) -> String {
        match self {
            Self::Measured {
                send_bytes_per_sec,
                recv_bytes_per_sec,
            } => format!(
                "↑ {} · ↓ {}",
                format_bytes_per_sec(*send_bytes_per_sec),
                format_bytes_per_sec(*recv_bytes_per_sec)
            ),
            Self::AwaitingMeasurement => "Awaiting measurement".to_owned(),
            Self::Unavailable => "Unavailable".to_owned(),
        }
    }
}

/// Shared local sampler that derives per-connection transport byte rates from
/// cumulative [`TransportByteCounters`] over actual elapsed time (`#1252`,
/// `#1282`).
///
/// Waits for a valid elapsed interval before reporting a rate, restarts cleanly
/// on path changes, carrier changes, counter resets, gaps, or invalidation, and
/// keeps independent connections strictly separate.
#[derive(Clone, Debug, Default)]
pub struct TrafficRateSampler {
    last_server_epoch: u64,
    entries: HashMap<String, TrafficRateState>,
}

#[derive(Clone, Debug)]
struct TrafficRateState {
    continuity_key: (String, ServingPathKind, Option<RelayLegCarrier>),
    last_sample_at_ms: u64,
    last_counters: TransportByteCounters,
    latest: TrafficRateReading,
}

impl TrafficRateSampler {
    /// Minimum elapsed interval (50 ms) required to compute a rate so
    /// back-to-back structural updates never divide by near-zero time.
    pub const MIN_VALID_INTERVAL_MS: u64 = 50;
    /// Maximum elapsed interval (5 s) before treating a pause as a continuity
    /// gap and waiting for a fresh valid interval.
    pub const MAX_VALID_GAP_MS: u64 = 5_000;

    /// Updates all connection rate baselines from `connections`, preferring
    /// each counter's server-side monotonic `sampled_at_ms` when present
    /// (falling back to `fallback_now_ms` otherwise). Restarts cleanly on a
    /// new `server_epoch`, non-monotonic timestamps, counter resets, path or
    /// carrier changes, or continuity gaps.
    pub fn sample_all(
        &mut self,
        server_epoch: u64,
        fallback_now_ms: u64,
        connections: &[LiveConnectionRecord],
    ) {
        if server_epoch != 0
            && self.last_server_epoch != 0
            && server_epoch != self.last_server_epoch
        {
            self.entries.clear();
        }
        if server_epoch != 0 {
            self.last_server_epoch = server_epoch;
        }
        self.entries.retain(|conn_id, _| {
            connections
                .iter()
                .any(|conn| conn.connection_id == *conn_id)
        });
        for conn in connections {
            let Some(primary) = &conn.primary else {
                self.entries.remove(&conn.connection_id);
                continue;
            };
            let Some(counters) = primary.traffic_counters else {
                self.entries.remove(&conn.connection_id);
                continue;
            };
            let sample_ms = if counters.sampled_at_ms > 0 {
                counters.sampled_at_ms
            } else {
                fallback_now_ms
            };
            let continuity_key = (
                primary.path_id.clone(),
                primary.kind,
                primary.this_device_carrier,
            );
            match self.entries.get_mut(&conn.connection_id) {
                Some(state)
                    if state.continuity_key == continuity_key
                        && sample_ms >= state.last_sample_at_ms
                        && counters.bytes_sent >= state.last_counters.bytes_sent
                        && counters.bytes_received >= state.last_counters.bytes_received =>
                {
                    let dt_ms = sample_ms - state.last_sample_at_ms;
                    if dt_ms < Self::MIN_VALID_INTERVAL_MS {
                        // Non-advancing or too close to prior sample; preserve current reading.
                        continue;
                    }
                    if dt_ms > Self::MAX_VALID_GAP_MS {
                        // Continuity gap: restart baseline and wait for a valid interval.
                        state.last_sample_at_ms = sample_ms;
                        state.last_counters = counters;
                        state.latest = TrafficRateReading::AwaitingMeasurement;
                        continue;
                    }
                    let d_sent = counters.bytes_sent - state.last_counters.bytes_sent;
                    let d_recv = counters.bytes_received - state.last_counters.bytes_received;
                    let dt = u128::from(dt_ms);
                    let send_bps = ((u128::from(d_sent) * 1000 + dt / 2) / dt)
                        .min(u128::from(u64::MAX)) as u64;
                    let recv_bps = ((u128::from(d_recv) * 1000 + dt / 2) / dt)
                        .min(u128::from(u64::MAX)) as u64;
                    state.last_sample_at_ms = sample_ms;
                    state.last_counters = counters;
                    state.latest = TrafficRateReading::Measured {
                        send_bytes_per_sec: send_bps,
                        recv_bytes_per_sec: recv_bps,
                    };
                }
                _ => {
                    // First sample, path/carrier change, clock reset, or counter reset:
                    // restart the rate window cleanly and await a valid interval.
                    self.entries.insert(
                        conn.connection_id.clone(),
                        TrafficRateState {
                            continuity_key,
                            last_sample_at_ms: sample_ms,
                            last_counters: counters,
                            latest: TrafficRateReading::AwaitingMeasurement,
                        },
                    );
                }
            }
        }
    }

    /// Returns the current traffic rate reading for `connection_id`, or
    /// `Unavailable` if the connection has no measurable counters.
    pub fn reading_for(&self, connection_id: &str) -> TrafficRateReading {
        self.entries
            .get(connection_id)
            .map_or(TrafficRateReading::Unavailable, |s| s.latest)
    }

    /// Clears all baselines (e.g. when all map windows hide/close or on stream
    /// staleness/invalidation) so resuming waits for a fresh valid interval.
    pub fn invalidate_all(&mut self) {
        self.entries.clear();
    }
}

/// Last observed direct attempt for this peer and address family. A
/// challenge must have actually left the socket to record a missing reply.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DirectProbe {
    NoReply,
    Answered,
    Validated,
}

/// Address-free local observations. Absence of evidence does not imply a
/// blocked route. Only distinct reflectors on one source can show variation.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UdpFamilyReport {
    /// At least one full-size request left the port and the round
    /// completed without an authenticated echo.
    pub no_echo: bool,
    pub reflected: bool,
    pub full_size: bool,
    pub mapping_varies: Option<bool>,
    pub direct: Option<DirectProbe>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NetworkReport {
    pub ipv4: UdpFamilyReport,
    pub ipv6: UdpFamilyReport,
}

impl NetworkReport {
    fn relay_note(&self) -> Option<String> {
        // Describe the furthest failed step. A success on the other
        // family is independent. Prefer concrete mapping evidence on ties.
        let (name, family) = [("IPv4", self.ipv4), ("IPv6", self.ipv6)]
            .into_iter()
            .filter(|(_, f)| {
                f.direct != Some(DirectProbe::Validated)
                    && (f.direct.is_some() || f.reflected || f.no_echo)
            })
            .max_by_key(|(_, f)| {
                (
                    f.direct == Some(DirectProbe::Answered),
                    f.direct == Some(DirectProbe::NoReply),
                    f.mapping_varies == Some(true),
                    f.full_size,
                    f.reflected,
                )
            })?;
        let mut note = String::from("Using relay.");
        if family.no_echo {
            note.push_str(&format!(
                " Recent {name} UDP checks to a relay went unanswered."
            ));
        } else if family.full_size {
            note.push_str(&format!(" A relay returned a full-size {name} UDP packet."));
        } else if family.reflected {
            note.push_str(&format!(" A relay answered a short {name} UDP check."));
        }
        match family.direct {
            Some(DirectProbe::NoReply) => note.push_str(&format!(
                " The other machine didn’t answer direct {name} probes."
            )),
            Some(DirectProbe::Answered) => note.push_str(&format!(
                " The other machine answered direct {name} probes. QUIC hasn’t validated that path."
            )),
            Some(DirectProbe::Validated) | None => {}
        }
        if family.mapping_varies == Some(true) {
            note.push_str(" UDP mappings differed across relay destinations.");
        }
        Some(note)
    }
}

/// Outcome for a single offered way in the local diagnostic snapshot.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WayCheck {
    Answered,
    NoAnswer,
    WrongIdentity,
    Skipped,
}

/// Passive local connectivity observation snapshot for one paired remote,
/// strictly separating the path carrying selected work, overlapping
/// connections, validated backups, attempts in progress, check age, repeated
/// fallback diagnostics, and bounded redacted history (ADR-0124, #1163,
/// #1190).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoteConnectivitySnapshot {
    pub remote: String,
    /// Path currently carrying selected work, if connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_work_path: Option<ServingPathKind>,
    /// All currently active connections (distinguishing overlapping
    /// connections when more than one exists).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<ActiveConnectionDetail>,
    /// Validated standby backup path, present ONLY after end-to-end
    /// validation (never inferred from a relay login or open association).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validated_backup: Option<ServingPathKind>,
    /// Attempts currently in progress (separate from active connections and
    /// offered ways).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<RemoteAttemptDetail>,
    /// Age of the latest explicit `Check connectivity` result in milliseconds;
    /// `None` when not checked or after network/pairing/way changes expired it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check_age_ms: Option<u64>,
    /// In the order of the reviewed offers. Expired together with the age.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub way_checks: Vec<WayCheck>,
    /// `true` when per-network/per-destination UDP suppression is active after
    /// consecutive UDP reachability failures with TCP working.
    #[serde(default)]
    pub udp_suppressed: bool,
    /// Typed diagnostic category explaining fallback or failure without raw
    /// strings or guessing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic_reason: Option<RemoteDiagnosticReason>,
    /// Local-only evidence. Excluded from shared topology and history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_report: Option<NetworkReport>,
    /// Bounded redacted history entries for this remote (<= 32, <= 15 min).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<RedactedHistoryEntry>,
    /// Pre-formatted anonymous redacted history text safe for clipboard copy.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub redacted_history_copy: String,
}

impl RemoteConnectivitySnapshot {
    /// Formats a redacted plain-text copy account for this remote's history.
    pub fn format_redacted_history_copy(entries: &[RedactedHistoryEntry]) -> String {
        if entries.is_empty() {
            return format!(
                "Shaman connectivity history (redacted)\n{EMPTY_CONNECTIVITY_HISTORY_MESSAGE}"
            );
        }
        let mut out = String::from("Shaman connectivity history (redacted)\n");
        for entry in entries {
            out.push_str("- ");
            out.push_str(&entry.format_line());
            out.push('\n');
        }
        out.trim_end().to_owned()
    }

    /// Single source of truth for the user-facing diagnostic note shown in
    /// connection details (never guesses firewall/NAT when UDP times out).
    pub fn diagnostic_note(&self) -> Option<String> {
        self.shared_diagnostic_note().or_else(|| {
            if self.selected_work_path == Some(ServingPathKind::RelayQuic) {
                self.network_report?.relay_note()
            } else {
                None
            }
        })
    }

    /// Only the existing pairing diagnostic may be shared with a peer.
    pub fn shared_diagnostic_note(&self) -> Option<String> {
        if self.udp_suppressed {
            Some(format!(
                "{UDP_DID_NOT_ANSWER}; preferring TCP for this destination on this network."
            ))
        } else {
            self.diagnostic_reason
                .and_then(RemoteDiagnosticReason::detail_note)
                .map(str::to_owned)
        }
    }

    /// Single source of truth for the clipboard/CLI redacted history text.
    pub fn effective_redacted_history_copy(&self) -> String {
        // Clipboard output is always reconstructed from allowlisted fields.
        Self::format_redacted_history_copy(&self.history)
    }

    /// Whether more than one active connection exists for this remote
    /// (including multiple overlapping connections on the same path kind).
    pub fn has_overlapping_connections(&self) -> bool {
        self.connections.iter().map(|c| c.connections).sum::<u32>() > 1
    }
}

/// Passive standing of local mDNS/DNS-SD discovery on this observer (local
/// loopback administration only; never crosses the Pairing wire; `#1286`).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LocalDiscoveryStanding {
    /// Local discovery browsing is active and accepting matched paired announcements.
    Active,
    /// Local discovery policy is disabled or OS local-network permission was denied.
    DeniedOrDisabled,
    /// Local discovery evidence has not been reported yet or is unavailable.
    #[default]
    Unavailable,
}

/// Passively classified physical/virtual kind of a receiving local interface
/// (`#1287`, `#1273`). Only `PhysicalEthernet` and `PhysicalWifi` are eligible
/// for cross-interface correlation; WSL, virtual, bridge, tunnel, and unknown
/// interfaces always stay separate.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LocalDiscoveryInterfaceKind {
    PhysicalEthernet,
    PhysicalWifi,
    Wsl,
    Virtual,
    Bridge,
    Tunnel,
    #[default]
    #[serde(other)]
    Unknown,
}

impl LocalDiscoveryInterfaceKind {
    /// Human-readable label in ordinary English sentence case.
    pub const fn label(self) -> &'static str {
        match self {
            Self::PhysicalEthernet => "Ethernet",
            Self::PhysicalWifi => "Wi-Fi",
            Self::Wsl => "WSL",
            Self::Virtual => "Virtual interface",
            Self::Bridge => "Bridge interface",
            Self::Tunnel => "Tunnel interface",
            Self::Unknown => "Interface",
        }
    }

    /// Whether this interface kind is eligible to participate in pairwise
    /// Ethernet + Wi-Fi correlation (`#1287`, `#1273`).
    pub const fn is_physical_lan(self) -> bool {
        matches!(self, Self::PhysicalEthernet | Self::PhysicalWifi)
    }
}

/// Platform readiness for cross-interface Ethernet + Wi-Fi discovery grouping
/// (`#1287`, `#1273`). Merging stays disabled until corroborated installed-
/// hardware examples are recorded for the platform; separate per-interface
/// groups remain fully usable in all states.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LocalDiscoveryPlatformSupport {
    /// Cross-interface merging is enabled for this platform (installed-hardware
    /// examples corroborated).
    Enabled,
    /// Platform correlation rules are implemented, but installed-hardware
    /// corroboration is still required before enabling merging on this platform.
    #[default]
    PendingHardwareVerification,
    /// Platform does not supply an independent corroboration signal (for
    /// example iPhone or an unsupported host configuration).
    Unsupported,
}

/// Independent corroboration source that agreed with matching current
/// announcements and compatible physical interfaces (`#1287`, `#1273`).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LocalDiscoveryCorroborationKind {
    /// OS identified network covering both physical adapters (e.g. Windows).
    IdentifiedNetwork,
    /// Fresh, unambiguous matching gateway IP and link-layer address on both
    /// physical interfaces (e.g. Windows or Linux).
    GatewayLinkLayer,
}

impl LocalDiscoveryCorroborationKind {
    /// Plain-English explanation of the independent corroborating evidence.
    pub const fn label(self) -> &'static str {
        match self {
            Self::IdentifiedNetwork => "OS identified network covering both adapters",
            Self::GatewayLinkLayer => {
                "Fresh, unambiguous gateway IP and link-layer address on both interfaces"
            }
        }
    }
}

/// One reversible, pairwise inferred local discovery group combining two
/// compatible physical interfaces (Ethernet and Wi-Fi) when all three tests
/// from `#1273` pass (`#1287`). Local loopback administration only; never
/// persisted, never crosses the Pairing wire, and never proves physical LAN
/// membership, reachability, or route carriage.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LocalDiscoveryInferredGroup {
    /// Sorted distinct OS interface indices combined into this pairwise
    /// inferred group.
    pub interface_indices: Vec<u32>,
    /// Independent corroboration source that agreed.
    pub corroboration: LocalDiscoveryCorroborationKind,
    /// Age in milliseconds of the corroboration evidence (the older of the two
    /// constituent interfaces' samples).
    pub corroboration_age_ms: u64,
    /// Remaining TTL in milliseconds before corroboration expires and the
    /// inferred group splits back to separate per-interface groups.
    pub corroboration_expires_in_ms: u64,
    /// Count of distinct matching current announcements (identical rotating
    /// instance, address, and ports) independently seen on both interfaces.
    pub shared_announcement_count: u32,
    /// Monotonic continuity generation for this inferred pair. Changes on
    /// split, roam, wake, contradiction, or expiry so custom labels never
    /// transfer across a break in continuity.
    #[serde(default)]
    pub continuity_generation: u64,
}

/// One accepted, current local discovery observation for a paired identity
/// scoped to this observer and one receiving interface (local loopback
/// administration only; never persisted or included in redacted diagnostic
/// copies; `#1286`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LocalDiscoveryAssociation {
    /// Full identity fingerprint of the paired machine that announced itself.
    pub fingerprint: String,
    /// Local remote alias matched by the accepted announcement.
    pub remote_name: String,
    /// Elapsed age in milliseconds since the latest accepted announcement for
    /// this identity on this interface.
    pub age_ms: u64,
    /// Remaining TTL in milliseconds before this observation expires if not
    /// refreshed.
    pub expires_in_ms: u64,
}

/// One independent per-interface local discovery group on this observer
/// (`#1286`, `#1287`). Always retained even when pairwise correlation produces
/// an entry in [`LocalDiscoverySnapshot::inferred_groups`], so splitting back
/// to separate groups is immediate and lossless.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LocalDiscoveryInterfaceGroup {
    /// Nonzero OS interface index on this observer.
    pub interface_index: u32,
    /// OS interface name (e.g. `en0`, `eth0`, `Ethernet`).
    pub interface_name: String,
    /// Passively classified physical/virtual kind of this receiving interface
    /// (`#1287`).
    #[serde(default)]
    pub interface_kind: LocalDiscoveryInterfaceKind,
    /// Passively available human-readable interface description, if any (never
    /// triggers a permission prompt or subprocess).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_description: Option<String>,
    /// Already available Wi-Fi network name (SSID) if passively known without
    /// prompting for OS permission; `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wifi_name: Option<String>,
    /// Monotonic browse generation that produced these observations, used to
    /// fence late snapshots.
    pub browse_generation: u64,
    /// Per-interface monotonic continuity generation (`#1286`): bumped
    /// whenever this receiving interface is removed, changes prefix/network,
    /// or restarts after wake/roam, while unaffected surviving interfaces keep
    /// their continuity generation and local user label.
    #[serde(default)]
    pub continuity_generation: u64,
    /// Elapsed age in milliseconds since the freshest accepted announcement in
    /// this interface group.
    pub freshest_age_ms: u64,
    /// Accepted, current paired-identity associations observed on this
    /// receiving interface (deduplicated per full fingerprint).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub associations: Vec<LocalDiscoveryAssociation>,
}

/// Coherent passive snapshot of this observer's current accepted local
/// discovery groups (`#1286`, `#1287`). Strictly memory-only and local
/// administration only; never persisted, never shared across pairings, and
/// never included in redacted diagnostic copies.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LocalDiscoverySnapshot {
    /// Passive standing of local discovery on this observer.
    #[serde(default)]
    pub standing: LocalDiscoveryStanding,
    /// Monotonic browse generation of the observer's `LanDiscoveryCache`.
    /// Bumps on wake, roam/network change, policy denial/change, or identity
    /// replacement so late observations are rejected cleanly.
    #[serde(default)]
    pub browse_generation: u64,
    /// Whether cross-interface Ethernet + Wi-Fi correlation is enabled,
    /// pending installed-hardware verification, or unsupported on this
    /// observer's platform (`#1287`).
    #[serde(default)]
    pub correlation_support: LocalDiscoveryPlatformSupport,
    /// Independent per-interface local discovery groups with at least one
    /// accepted, current paired-identity announcement.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<LocalDiscoveryInterfaceGroup>,
    /// Reversible pairwise inferred groups combining compatible physical
    /// interfaces from `groups` when all three `#1273` tests pass and
    /// `correlation_support == Enabled` (`#1287`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inferred_groups: Vec<LocalDiscoveryInferredGroup>,
}

/// Structured input for recording one significant connectivity transition into
/// [`ConnectivityHistory`] (`#1252`, `#1281`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnectivityHistoryEvent {
    pub direction: ConnectionDirection,
    pub connection_id: Option<String>,
    pub transition: ConnectivityTransitionKind,
    pub previous_path: Option<ServingPathKind>,
    pub path: Option<ServingPathKind>,
    pub carrier: Option<RelayLegCarrier>,
    pub reason: RemoteDiagnosticReason,
    pub replacement_connection_id: Option<String>,
}

impl ConnectivityHistoryEvent {
    pub fn outgoing(transition: ConnectivityTransitionKind) -> Self {
        Self {
            direction: ConnectionDirection::Outgoing,
            connection_id: None,
            transition,
            previous_path: None,
            path: None,
            carrier: None,
            reason: RemoteDiagnosticReason::None,
            replacement_connection_id: None,
        }
    }

    pub fn incoming(transition: ConnectivityTransitionKind) -> Self {
        Self {
            direction: ConnectionDirection::Incoming,
            connection_id: None,
            transition,
            previous_path: None,
            path: None,
            carrier: None,
            reason: RemoteDiagnosticReason::None,
            replacement_connection_id: None,
        }
    }

    pub fn with_connection_id(mut self, connection_id: impl Into<String>) -> Self {
        self.connection_id = Some(connection_id.into());
        self
    }

    pub fn with_previous_path(mut self, previous_path: Option<ServingPathKind>) -> Self {
        self.previous_path = previous_path;
        self
    }

    pub fn with_path(mut self, path: Option<ServingPathKind>) -> Self {
        self.path = path;
        self
    }

    pub fn with_carrier(mut self, carrier: Option<RelayLegCarrier>) -> Self {
        self.carrier = carrier;
        self
    }

    pub fn with_reason(mut self, reason: RemoteDiagnosticReason) -> Self {
        self.reason = reason;
        self
    }

    pub fn with_replacement_connection_id(mut self, replacement_id: impl Into<String>) -> Self {
        self.replacement_connection_id = Some(replacement_id.into());
        self
    }
}

/// Bounded in-memory connectivity history store enforcing 15-minute retention,
/// 32 events per remote, 512 events total, repeat-count coalescing without
/// hiding reversals or combining independent connections, immediate clearing on
/// removal or identity replacement, and strictly anonymous redacted snapshots
/// (ADR-0124, #1163, #1190, #1252, #1281).
///
/// Uses caller-supplied monotonic millisecond timestamps so tests can drive
/// 15-minute expiry deterministically without sleeping.
#[derive(Clone, Debug)]
pub struct ConnectivityHistory {
    ttl_ms: u64,
    max_per_remote: usize,
    max_total: usize,
    next_sequence: u64,
    next_slot: u32,
    next_connection_slot: u32,
    remote_slots: HashMap<(ConnectionDirection, String), u32>,
    connection_slots: HashMap<String, u32>,
    truncated_remotes: std::collections::HashSet<(ConnectionDirection, String)>,
    entries: VecDeque<StoredHistoryEntry>,
}

#[derive(Clone, Debug)]
struct StoredHistoryEntry {
    sequence: u64,
    direction: ConnectionDirection,
    remote_key: String,
    remote_slot: u32,
    connection_id: Option<String>,
    connection_slot: Option<u32>,
    transition: ConnectivityTransitionKind,
    previous_path: Option<ServingPathKind>,
    path: Option<ServingPathKind>,
    carrier: Option<RelayLegCarrier>,
    reason: RemoteDiagnosticReason,
    replacement_connection_id: Option<String>,
    repeat_count: u32,
    last_seen_ms: u64,
}

impl StoredHistoryEntry {
    fn to_redacted(&self, now_ms: u64) -> RedactedHistoryEntry {
        RedactedHistoryEntry {
            sequence: self.sequence,
            remote_slot: self.remote_slot,
            connection_id: self.connection_id.clone(),
            connection_slot: self.connection_slot,
            direction: Some(self.direction),
            transition: self.transition,
            previous_path: self.previous_path,
            path: self.path,
            carrier: self.carrier,
            reason: self.reason,
            replacement_connection_id: self.replacement_connection_id.clone(),
            repeat_count: self.repeat_count,
            elapsed_ms: now_ms.saturating_sub(self.last_seen_ms),
        }
    }
}

impl Default for ConnectivityHistory {
    fn default() -> Self {
        Self::new(
            CONNECTIVITY_HISTORY_TTL,
            MAX_HISTORY_EVENTS_PER_REMOTE,
            MAX_HISTORY_EVENTS_TOTAL,
        )
    }
}

impl ConnectivityHistory {
    pub fn new(ttl: Duration, max_per_remote: usize, max_total: usize) -> Self {
        Self {
            ttl_ms: ttl.as_millis().min(u128::from(u64::MAX)) as u64,
            max_per_remote: max_per_remote.max(1),
            max_total: max_total.max(1),
            next_sequence: 1,
            next_slot: 1,
            next_connection_slot: 1,
            remote_slots: HashMap::new(),
            connection_slots: HashMap::new(),
            truncated_remotes: std::collections::HashSet::new(),
            entries: VecDeque::new(),
        }
    }

    fn slot_for(&mut self, direction: ConnectionDirection, remote_key: &str) -> u32 {
        let key = (direction, remote_key.to_owned());
        if let Some(&slot) = self.remote_slots.get(&key) {
            return slot;
        }
        let slot = self.next_slot;
        self.next_slot = self.next_slot.saturating_add(1).max(1);
        self.remote_slots.insert(key, slot);
        slot
    }

    fn connection_slot_for(&mut self, connection_id: Option<&str>) -> Option<u32> {
        let id = connection_id?;
        if let Some(&slot) = self.connection_slots.get(id) {
            return Some(slot);
        }
        let slot = self.next_connection_slot;
        self.next_connection_slot = self.next_connection_slot.saturating_add(1).max(1);
        self.connection_slots.insert(id.to_owned(), slot);
        Some(slot)
    }

    /// Prunes entries older than `ttl_ms` relative to `now_ms`.
    pub fn prune(&mut self, now_ms: u64) {
        self.entries
            .retain(|entry| now_ms.saturating_sub(entry.last_seen_ms) <= self.ttl_ms);
    }

    /// Records one significant connectivity transition for outgoing `remote_key`
    /// at monotonic millisecond timestamp `now_ms`. Consecutive identical
    /// `(remote_key, transition, path, reason)` events coalesce by
    /// incrementing `repeat_count`.
    pub fn record(
        &mut self,
        remote_key: &str,
        transition: ConnectivityTransitionKind,
        path: Option<ServingPathKind>,
        reason: RemoteDiagnosticReason,
        now_ms: u64,
    ) {
        self.record_event(
            remote_key,
            ConnectivityHistoryEvent::outgoing(transition)
                .with_path(path)
                .with_reason(reason),
            now_ms,
        );
    }

    /// Records one structured connectivity transition for `remote_key` at
    /// monotonic millisecond timestamp `now_ms` (`#1252`, `#1281`).
    ///
    /// Coalesces consecutive equivalent events for the same connection without
    /// combining independent connections or hiding reversals.
    pub fn record_event(&mut self, remote_key: &str, event: ConnectivityHistoryEvent, now_ms: u64) {
        self.prune(now_ms);
        let slot = self.slot_for(event.direction, remote_key);
        let conn_slot = self.connection_slot_for(event.connection_id.as_deref());

        // Find the immediately preceding event that would appear in this
        // connection's timeline (same pairing direction & remote, and either
        // the same connection or a pairing-level event). Independent
        // connections on the same remote never block or combine with each
        // other, while any reversal or intervening pairing-level event starts
        // a fresh entry.
        let coalesce_idx = self.entries.iter().rposition(|entry| {
            entry.direction == event.direction
                && entry.remote_key == remote_key
                && (entry.connection_id == event.connection_id
                    || entry.connection_id.is_none()
                    || event.connection_id.is_none())
        });
        if let Some(idx) = coalesce_idx {
            let matches = {
                let last = &self.entries[idx];
                last.connection_id == event.connection_id
                    && last.transition == event.transition
                    && last.previous_path == event.previous_path
                    && last.path == event.path
                    && last.carrier == event.carrier
                    && last.reason == event.reason
                    && last.replacement_connection_id == event.replacement_connection_id
            };
            if matches {
                if let Some(mut entry) = self.entries.remove(idx) {
                    entry.repeat_count = entry.repeat_count.saturating_add(1);
                    entry.last_seen_ms = now_ms;
                    self.entries.push_back(entry);
                }
                return;
            }
        }

        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1).max(1);
        self.entries.push_back(StoredHistoryEntry {
            sequence,
            direction: event.direction,
            remote_key: remote_key.to_owned(),
            remote_slot: slot,
            connection_id: event.connection_id,
            connection_slot: conn_slot,
            transition: event.transition,
            previous_path: event.previous_path,
            path: event.path,
            carrier: event.carrier,
            reason: event.reason,
            replacement_connection_id: event.replacement_connection_id,
            repeat_count: 1,
            last_seen_ms: now_ms,
        });
        // Enforce per-remote cap (32) by dropping oldest entry for this remote.
        let mut count_for_remote = self
            .entries
            .iter()
            .filter(|entry| entry.direction == event.direction && entry.remote_key == remote_key)
            .count();
        while count_for_remote > self.max_per_remote {
            if let Some(idx) = self.entries.iter().position(|entry| {
                entry.direction == event.direction && entry.remote_key == remote_key
            }) {
                self.entries.remove(idx);
                self.truncated_remotes
                    .insert((event.direction, remote_key.to_owned()));
                count_for_remote -= 1;
            } else {
                break;
            }
        }
        // Enforce global cap (512) by dropping globally oldest entries.
        while self.entries.len() > self.max_total {
            if let Some(popped) = self.entries.pop_front() {
                self.truncated_remotes
                    .insert((popped.direction, popped.remote_key));
            }
        }
    }

    /// Rekeys retained history when a paired outgoing remote is renamed
    /// (preserving anonymous slot and bounded entries without leaking the name).
    pub fn rename_remote(&mut self, from: &str, to: &str) {
        if from == to {
            return;
        }
        if let Some(slot) = self
            .remote_slots
            .remove(&(ConnectionDirection::Outgoing, from.to_owned()))
        {
            self.remote_slots
                .insert((ConnectionDirection::Outgoing, to.to_owned()), slot);
        }
        if self
            .truncated_remotes
            .remove(&(ConnectionDirection::Outgoing, from.to_owned()))
        {
            self.truncated_remotes
                .insert((ConnectionDirection::Outgoing, to.to_owned()));
        }
        for entry in &mut self.entries {
            if entry.direction == ConnectionDirection::Outgoing && entry.remote_key == from {
                entry.remote_key = to.to_owned();
            }
        }
    }

    /// Clears all retained history for outgoing `remote_key` (must be called on
    /// remote removal or remote identity replacement; ADR-0124, `#1281`).
    pub fn clear_remote(&mut self, remote_key: &str) {
        self.clear_scoped(ConnectionDirection::Outgoing, remote_key);
    }

    /// Clears all retained history for incoming `peer_id` (must be called on
    /// peer removal or identity replacement; `#1281`).
    pub fn clear_incoming_peer(&mut self, peer_id: &str) {
        self.clear_scoped(ConnectionDirection::Incoming, peer_id);
    }

    fn clear_scoped(&mut self, direction: ConnectionDirection, remote_key: &str) {
        let mut removed_conns = Vec::new();
        self.entries.retain(|entry| {
            let drop_it = entry.direction == direction && entry.remote_key == remote_key;
            if drop_it && let Some(conn_id) = &entry.connection_id {
                removed_conns.push(conn_id.clone());
            }
            !drop_it
        });
        for conn_id in removed_conns {
            self.connection_slots.remove(&conn_id);
        }
        self.remote_slots
            .remove(&(direction, remote_key.to_owned()));
        self.truncated_remotes
            .remove(&(direction, remote_key.to_owned()));
    }

    /// Clears all retained history across every remote and peer (must be called
    /// on local identity replacement; ADR-0124, `#1281`).
    pub fn clear_all(&mut self) {
        self.entries.clear();
        self.remote_slots.clear();
        self.connection_slots.clear();
        self.truncated_remotes.clear();
    }

    /// Returns whether earlier events for `(direction, remote_key)` were
    /// evicted by retention limits (`#1252`, `#1299`).
    pub fn is_remote_truncated(&self, direction: ConnectionDirection, remote_key: &str) -> bool {
        self.truncated_remotes
            .contains(&(direction, remote_key.to_owned()))
    }

    /// Returns bounded redacted history entries for outgoing `remote_key`
    /// (newest first), pruned against `now_ms`.
    pub fn entries_for_remote(
        &mut self,
        remote_key: &str,
        now_ms: u64,
    ) -> Vec<RedactedHistoryEntry> {
        self.prune(now_ms);
        self.entries
            .iter()
            .rev()
            .filter(|entry| {
                entry.direction == ConnectionDirection::Outgoing && entry.remote_key == remote_key
            })
            .map(|entry| entry.to_redacted(now_ms))
            .collect()
    }

    /// Returns bounded redacted history entries for incoming `peer_id` (newest
    /// first), pruned against `now_ms`.
    pub fn entries_for_incoming_peer(
        &mut self,
        peer_id: &str,
        now_ms: u64,
    ) -> Vec<RedactedHistoryEntry> {
        self.prune(now_ms);
        self.entries
            .iter()
            .rev()
            .filter(|entry| {
                entry.direction == ConnectionDirection::Incoming && entry.remote_key == peer_id
            })
            .map(|entry| entry.to_redacted(now_ms))
            .collect()
    }

    /// Returns bounded redacted history snapshots for every incoming peer that
    /// currently has retained entries, pruned against `now_ms` (`#1281`).
    pub fn incoming_peer_snapshots(&mut self, now_ms: u64) -> Vec<IncomingPeerHistorySnapshot> {
        self.prune(now_ms);
        let mut by_peer: std::collections::BTreeMap<String, Vec<RedactedHistoryEntry>> =
            std::collections::BTreeMap::new();
        for entry in self.entries.iter().rev() {
            if entry.direction == ConnectionDirection::Incoming {
                by_peer
                    .entry(entry.remote_key.clone())
                    .or_default()
                    .push(entry.to_redacted(now_ms));
            }
        }
        by_peer
            .into_iter()
            .map(|(peer_id, history)| IncomingPeerHistorySnapshot { peer_id, history })
            .collect()
    }

    /// Returns all retained redacted history entries across remotes (newest
    /// first), pruned against `now_ms`.
    pub fn all_entries(&mut self, now_ms: u64) -> Vec<RedactedHistoryEntry> {
        self.prune(now_ms);
        self.entries
            .iter()
            .rev()
            .map(|entry| entry.to_redacted(now_ms))
            .collect()
    }

    /// Formats a redacted clipboard-ready copy for one remote (when `Some`) or
    /// all remotes (when `None`).
    pub fn redacted_copy(&mut self, remote_key: Option<&str>, now_ms: u64) -> String {
        let entries = match remote_key {
            Some(key) => self.entries_for_remote(key, now_ms),
            None => self.all_entries(now_ms),
        };
        RemoteConnectivitySnapshot::format_redacted_history_copy(&entries)
    }

    /// Total retained entries before pruning (for tests and assertions).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// SSE event name carrying an initial coherent [`LocalConnectivitySnapshot`]
/// over authenticated loopback (`GET /v1/pairing/connectivity/events`).
pub const LOCAL_CONNECTIVITY_SNAPSHOT_EVENT: &str = "snapshot";

/// SSE event name carrying a revisioned coherent [`LocalConnectivitySnapshot`]
/// update over authenticated loopback (`GET /v1/pairing/connectivity/events`).
pub const LOCAL_CONNECTIVITY_CHANGED_EVENT: &str = "changed";

/// SSE event name carrying a local delivery [`LocalConnectivityHeartbeat`]
/// every 10 s over authenticated loopback (`GET /v1/pairing/connectivity/events`,
/// `#1280`). Confirms local stream continuity only and never refreshes peer or
/// backup evidence ages.
pub const LOCAL_CONNECTIVITY_HEARTBEAT_EVENT: &str = "heartbeat";

/// Local delivery heartbeat payload sent over authenticated loopback SSE
/// (`#1280`). Carries the server's latest published revision so viewers can
/// detect missed revisions and resnapshot immediately without refreshing any
/// peer or backup evidence age.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LocalConnectivityHeartbeat {
    /// Latest connectivity snapshot revision published by this Server process.
    pub revision: u64,
}

/// Direction of a directed pairing for one live authenticated connection
/// (local loopback administration only; never crosses the Pairing wire).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ConnectionDirection {
    /// This machine redeemed the remote's invite (`This machine -> Remote`).
    Outgoing,
    /// An enrolled peer connected to this machine's Server (`Peer -> This machine`).
    Incoming,
}

impl ConnectionDirection {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Outgoing => "Outgoing",
            Self::Incoming => "Incoming",
        }
    }

    pub const fn arrow(self) -> &'static str {
        match self {
            Self::Outgoing => "→",
            Self::Incoming => "←",
        }
    }
}

/// Work standing of one live authenticated connection, derived strictly from
/// actual subscription lifetimes and connection retirement — never inferred
/// from raw bytes or transport preference (`#1278`).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ConnectionWorkState {
    /// At least one actual subscription is bound to this connection (including
    /// a quiet stream that has not sent recent bytes).
    CarryingWork,
    /// Established and open with no active subscriptions bound to it.
    Idle,
    /// Retired from new work while finishing existing work until actual close.
    Draining,
    /// Work standing could not be determined from available evidence.
    #[default]
    #[serde(other)]
    Unknown,
}

impl ConnectionWorkState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::CarryingWork => "Carrying work",
            Self::Idle => "Idle",
            Self::Draining => "Draining",
            Self::Unknown => "Work state unknown",
        }
    }

    pub const fn detail_label(self) -> &'static str {
        match self {
            Self::CarryingWork => "Carrying work",
            Self::Idle => "Idle · no active subscriptions",
            Self::Draining => "Draining · finishing existing work",
            Self::Unknown => "Work state unknown",
        }
    }
}

/// Explicit marker for evidence that is absent or unobserved on a live
/// connection, so missing facts are labelled honestly rather than guessed
/// (`#1243`, `#1248`, `#1278`).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MissingConnectionEvidence {
    PrimaryPath,
    Backups,
    ThisDeviceRelayCarrier,
    RemoteRelayCarrier,
    WorkState,
    Subscriptions,
    #[serde(other)]
    Unknown,
}

impl MissingConnectionEvidence {
    pub const fn label(self) -> &'static str {
        match self {
            Self::PrimaryPath => "Primary path unknown",
            Self::Backups => "Backup evidence incomplete",
            Self::ThisDeviceRelayCarrier => "This device relay carrier unknown",
            Self::RemoteRelayCarrier => "Remote relay carrier unknown",
            Self::WorkState => "Work state unknown",
            Self::Subscriptions => "Active subscriptions unknown",
            Self::Unknown => "Some connection evidence unavailable",
        }
    }
}

/// Whether backup path evidence for a live connection is complete (`#1279`).
///
/// Only `Complete` with an empty `backups` list warrants showing `"No backup"`.
/// When `Incomplete`, an empty `backups` list must be shown as `"Backup unknown"`.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BackupEvidence {
    Complete,
    #[default]
    #[serde(other)]
    Incomplete,
}

/// Kind of long-lived subscription bound to a live connection (`#1278`).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionKind {
    SessionEvents,
    BrokeredSubagentEvents,
    SubagentTreeEvents,
    GlobalEvents,
    #[serde(other)]
    Unknown,
}

impl SubscriptionKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::SessionEvents => "Session stream",
            Self::BrokeredSubagentEvents => "Subagent stream",
            Self::SubagentTreeEvents => "Subagent tree stream",
            Self::GlobalEvents => "Server event stream",
            Self::Unknown => "Subscription",
        }
    }
}

/// One actual subscription bound to a specific live connection for the
/// duration of its stream lifetime (including quiet streams).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BoundSubscription {
    /// Process-local opaque subscription identifier.
    pub subscription_id: String,
    pub kind: SubscriptionKind,
    /// Session identifier when this subscription follows a specific session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl BoundSubscription {
    pub fn label(&self) -> String {
        match &self.session_id {
            Some(session_id) => format!("{} · {session_id}", self.kind.label()),
            None => self.kind.label().to_owned(),
        }
    }
}

/// Classifies an HTTP request path on a paired connection as an actual
/// subscription stream, returning its [`SubscriptionKind`] and optional
/// session ID. Ordinary RPC requests and non-GET requests return `None`.
pub fn classify_subscription_path(
    is_get: bool,
    path: &str,
) -> Option<(SubscriptionKind, Option<String>)> {
    if !is_get {
        return None;
    }
    let path = path.split('?').next().unwrap_or(path);
    let path = path.strip_prefix("/v1/pairing/proxy").unwrap_or(path);
    if path == "/v1/events" || path == "/v1/session-events" {
        return Some((SubscriptionKind::GlobalEvents, None));
    }
    let rest = path.strip_prefix("/v1/sessions/")?;
    if let Some(session_id) = rest.strip_suffix("/events") {
        if let Some(session_id) = session_id.strip_suffix("/subagent-tree") {
            if !session_id.is_empty() && !session_id.contains('/') {
                return Some((
                    SubscriptionKind::SubagentTreeEvents,
                    Some(session_id.to_owned()),
                ));
            }
            return None;
        }
        if !session_id.is_empty() && !session_id.contains('/') {
            return Some((SubscriptionKind::SessionEvents, Some(session_id.to_owned())));
        }
        return None;
    }
    if let Some(session_id) = rest.strip_suffix("/brokered-events")
        && !session_id.is_empty()
        && !session_id.contains('/')
    {
        return Some((
            SubscriptionKind::BrokeredSubagentEvents,
            Some(session_id.to_owned()),
        ));
    }
    None
}

/// Standing of passive local Tailscale status collection on this machine
/// (`#1288`). Strictly local administration; never crosses the Pairing wire.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TailscaleStatusStanding {
    /// Tailscale address matching is turned off in desktop settings.
    Disabled,
    /// Tailscale is not installed, not running, signed out, or unsupported on
    /// this machine. Enrichment is hidden quietly.
    #[default]
    Unavailable,
    /// Local Tailscale status access was explicitly denied under existing
    /// permissions. Explained in details without prompting or elevating.
    Denied,
    /// A fresh local Tailscale status sample was read and correlated against
    /// live sockets.
    Available,
    /// The last Tailscale status refresh failed, timed out, or expired
    /// (including after wake, roam, or profile change); derived matches are
    /// cleared until fresh status arrives.
    Stale,
    #[serde(other)]
    Unknown,
}

impl TailscaleStatusStanding {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Disabled => "Disabled",
            Self::Unavailable => "Unavailable",
            Self::Denied => "Permission denied",
            Self::Available => "Available",
            Self::Stale => "Stale",
            Self::Unknown => "Unknown",
        }
    }

    /// Plain-English explanation shown in inspector details when enrichment is
    /// unavailable due to permission denial or stale evidence. Returns `None`
    /// when enrichment should be hidden quietly (`Disabled`, `Unavailable`,
    /// `Available`, `Unknown`).
    pub const fn detail_words(self) -> Option<&'static str> {
        match self {
            Self::Denied => Some(
                "Local Tailscale status access was denied under existing permissions. Shaman will not prompt or elevate.",
            ),
            Self::Stale => Some(
                "Local Tailscale status is stale; derived address matches are withheld until a fresh status sample arrives.",
            ),
            Self::Disabled | Self::Unavailable | Self::Available | Self::Unknown => None,
        }
    }
}

/// Strength of passive local Tailscale attribution for a live Shaman path's
/// actual current socket (`#1288`, `#1289`, `#1247`).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TailscaleAttribution {
    /// Live outer remote socket IP uniquely matches one Tailscale peer's
    /// `TailscaleIPs`, without corroborated local socket and tunnel evidence.
    #[default]
    AddressMatch,
    /// Corroborated by BOTH the local socket using a local `Self` Tailscale
    /// address AND local OS tunnel/route evidence confirming egress through
    /// the Tailscale tunnel interface (with no conflicting route evidence).
    LikelyViaTailscale,
    #[serde(other)]
    Unknown,
}

/// Which supported Tailscale route mechanism was matched for this live socket
/// (`#1289`, `#1245`, `#1247`).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TailscaleRouteKind {
    /// Remote socket IP matched a peer's own `TailscaleIPs`.
    #[default]
    DirectPeer,
    /// Remote socket IP matched a peer's most-specific `PrimaryRoutes` CIDR
    /// and was corroborated by local socket and OS tunnel routing (advertised-
    /// only prefixes and conflicting LAN routes are suppressed).
    SubnetRouter,
    /// Remote socket was corroborated through the unique selected Tailscale
    /// exit node (`ExitNode == true`) by local socket and OS tunnel routing
    /// (exit offers and LAN exceptions are suppressed).
    ExitNode,
    #[serde(other)]
    Unknown,
}

impl TailscaleRouteKind {
    /// Plain-English inspector label for the corroborated route mechanism.
    pub const fn inspector_label(self, attribution: TailscaleAttribution) -> Option<&'static str> {
        match (attribution, self) {
            (TailscaleAttribution::LikelyViaTailscale, Self::DirectPeer) => {
                Some("Corroborated local socket and tunnel")
            }
            (TailscaleAttribution::LikelyViaTailscale, Self::SubnetRouter) => {
                Some("Corroborated subnet router")
            }
            (TailscaleAttribution::LikelyViaTailscale, Self::ExitNode) => {
                Some("Selected exit node")
            }
            _ => None,
        }
    }
}

/// Fresh active carrier reported by the matched Tailscale peer in local
/// `tailscale status --json` (`#1289`, `#1245`, `#1247`).
///
/// Strictly separate from Shaman's own transport: a direct Shaman connection
/// can coexist with a Tailscale peer reporting DERP, and exact carriage for
/// this Shaman flow always remains unknown. Idle, offline, conflicting,
/// incomplete, or expired observations remain [`Self::Unknown`].
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TailscalePeerCarrier {
    /// Active peer (`Active == true`, not offline) with non-empty `CurAddr`
    /// and empty `PeerRelay`.
    Direct,
    /// Active peer (`Active == true`, not offline) with non-empty `PeerRelay`
    /// and empty `CurAddr`.
    PeerRelay,
    /// Active peer (`Active == true`, not offline) with empty `CurAddr`,
    /// explicitly present empty `PeerRelay`, and non-empty `Relay`.
    Derp,
    /// Idle peer (never inferred from an idle `Relay` field), offline,
    /// contradictory (`CurAddr` and `PeerRelay` both set), incomplete schema
    /// (missing `PeerRelay` key), or expired sample.
    #[default]
    #[serde(other)]
    Unknown,
}

/// Passive Tailscale address match and optional corroborated route / peer
/// status for one live path's actual current socket, kept strictly separate
/// from Shaman's own transport (`#1288`, `#1289`).
///
/// Contains NO peer names, IP addresses, CIDR prefixes, interface names, DERP
/// region codes, profile identifiers, or raw inventory so redaction holds
/// structurally across snapshots, history, and copies.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TailscaleAddressMatch {
    /// Elapsed milliseconds since the local Tailscale status sample used for
    /// this correlation was taken.
    pub sample_age_ms: u64,
    /// `true` when this match applies ONLY to the observed local leg to a
    /// Shaman relay (`RelayQuic` / `RelayHttp2WebSocket`), never transferring
    /// to the destination machine or far leg.
    #[serde(default)]
    pub relay_local_leg_only: bool,
    /// Whether attribution is a remote-address match only or corroborated by
    /// local socket and tunnel/route evidence (`#1289`).
    #[serde(default)]
    pub attribution: TailscaleAttribution,
    /// Which supported Tailscale route mechanism was matched (`#1289`).
    #[serde(default)]
    pub route_kind: TailscaleRouteKind,
    /// Fresh active carrier reported for the matched Tailscale peer, or
    /// `Unknown` on idle, offline, conflicting, or incomplete observations
    /// (`#1289`).
    #[serde(default)]
    pub peer_carrier: TailscalePeerCarrier,
}

impl TailscaleAddressMatch {
    /// Short badge label rendered beside (never replacing) Shaman transport.
    pub const fn badge_label(&self) -> &'static str {
        match self.attribution {
            TailscaleAttribution::LikelyViaTailscale => "Likely via Tailscale",
            TailscaleAttribution::AddressMatch | TailscaleAttribution::Unknown => "Address match",
        }
    }

    /// Graph/list segment label kept distinct from Shaman transport.
    /// Never contains DERP or Shaman relay terms when Shaman is direct.
    pub const fn tag_label(&self) -> &'static str {
        match (self.relay_local_leg_only, self.attribution) {
            (true, TailscaleAttribution::LikelyViaTailscale) => "Local leg · Likely via Tailscale",
            (false, TailscaleAttribution::LikelyViaTailscale) => "Likely via Tailscale",
            (true, _) => "Local leg · Tailscale: Address match",
            (false, _) => "Tailscale: Address match",
        }
    }

    /// Inspector label for the corroborated Tailscale route mechanism, when
    /// local socket and tunnel evidence is corroborated.
    pub const fn route_label(&self) -> Option<&'static str> {
        self.route_kind.inspector_label(self.attribution)
    }

    /// Concise inspector value for the matched Tailscale peer's fresh active
    /// carrier status.
    pub const fn peer_status_label(&self) -> &'static str {
        match self.peer_carrier {
            TailscalePeerCarrier::Direct => "Direct (UDP)",
            TailscalePeerCarrier::PeerRelay => "Peer relay",
            TailscalePeerCarrier::Derp => "DERP",
            TailscalePeerCarrier::Unknown => "Unknown",
        }
    }

    /// Inspector explanation distinguishing address correlation and
    /// corroborated tunnel/route evidence from exact flow carriage, and
    /// keeping relay matches scoped to the observed local leg.
    pub fn inspector_summary(&self) -> String {
        let age = format_elapsed_age(self.sample_age_ms);
        match (self.attribution, self.route_kind, self.relay_local_leg_only) {
            (TailscaleAttribution::LikelyViaTailscale, TailscaleRouteKind::SubnetRouter, true) => {
                format!(
                    "Local relay leg socket and route corroborate a Tailscale subnet router · sampled {age}. Far leg and destination machine are unaffected. Exact carriage remains unknown."
                )
            }
            (TailscaleAttribution::LikelyViaTailscale, TailscaleRouteKind::SubnetRouter, false) => {
                format!(
                    "Local socket and route corroborate a Tailscale subnet router · sampled {age}. Exact carriage remains unknown."
                )
            }
            (TailscaleAttribution::LikelyViaTailscale, TailscaleRouteKind::ExitNode, true) => {
                format!(
                    "Local relay leg socket and route corroborate the selected Tailscale exit node · sampled {age}. Far leg, onward carriage beyond the exit node, and exact flow carriage remain unknown."
                )
            }
            (TailscaleAttribution::LikelyViaTailscale, TailscaleRouteKind::ExitNode, false) => {
                format!(
                    "Local socket and route corroborate the selected Tailscale exit node · sampled {age}. Onward carriage beyond the exit node and exact flow carriage remain unknown."
                )
            }
            (TailscaleAttribution::LikelyViaTailscale, _, true) => {
                format!(
                    "Local relay leg socket and tunnel match Tailscale · sampled {age}. Far leg and destination machine are unaffected. Exact carriage remains unknown."
                )
            }
            (TailscaleAttribution::LikelyViaTailscale, _, false) => {
                format!(
                    "Local socket and tunnel match this Tailscale peer · sampled {age}. Exact carriage remains unknown."
                )
            }
            (_, _, true) => {
                format!(
                    "Local relay leg address matches a Tailscale peer · sampled {age}. Far leg and destination machine are unaffected. Exact carriage remains unknown."
                )
            }
            (_, _, false) => {
                format!(
                    "Address matches a Tailscale peer · sampled {age}. Exact carriage remains unknown."
                )
            }
        }
    }

    /// Inspector explanation for the matched Tailscale peer's fresh active
    /// status with sample age, explicitly noting that UDP and DERP may coexist
    /// when DERP is reported and never inferring carriage from an idle relay
    /// field.
    pub fn peer_status_summary(&self) -> String {
        let age = format_elapsed_age(self.sample_age_ms);
        match self.peer_carrier {
            TailscalePeerCarrier::Direct => format!(
                "Tailscale peer reports direct (UDP) · {age}. Exact carriage for this Shaman flow remains unknown."
            ),
            TailscalePeerCarrier::PeerRelay => format!(
                "Tailscale peer reports peer relay · {age}. Exact carriage for this Shaman flow remains unknown."
            ),
            TailscalePeerCarrier::Derp => format!(
                "Tailscale peer reports DERP · {age}. UDP and DERP may coexist; exact carriage for this Shaman flow remains unknown."
            ),
            TailscalePeerCarrier::Unknown => format!(
                "Tailscale peer carrier unknown · sampled {age}. Idle, offline, incomplete, or conflicting peer status does not identify a current carrier."
            ),
        }
    }

    pub fn advance_age_ms(&mut self, elapsed_ms: u64) {
        self.sample_age_ms = self.sample_age_ms.saturating_add(elapsed_ms);
    }
}

/// One actual transport path instance backing a live connection's primary path
/// (`#1248`, `#1278`). Distinct path instances keep distinct `path_id` values
/// even when their [`ServingPathKind`] matches.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PathInstance {
    /// Process-local opaque identifier for this actual path instance.
    pub path_id: String,
    pub kind: ServingPathKind,
    /// Carrier on this machine's relay leg, present ONLY where known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub this_device_carrier: Option<RelayLegCarrier>,
    /// Carrier on the remote peer's relay leg, present ONLY where known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_carrier: Option<RelayLegCarrier>,
    /// Elapsed milliseconds since the last actual transport response (ACK,
    /// HTTP response, or on-path response) on this primary path, or `None`
    /// when not yet observed. Never refreshed by sending a probe or by a
    /// local delivery heartbeat (`#1248`, `#1280`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_response_age_ms: Option<u64>,
    /// Measured smoothed end-to-end latency on this primary path, or
    /// awaiting/unavailable (`#1252`, `#1282`).
    #[serde(default)]
    pub latency: PathLatencyReading,
    /// Rolling 30-second sending-path packet loss estimate (local expanded
    /// details only; `#1252`, `#1282`).
    #[serde(default)]
    pub loss: PathLossReading,
    /// Raw cumulative local transport byte counters on this path, when
    /// measurable (local expanded details only; `#1252`, `#1282`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic_counters: Option<TransportByteCounters>,
    /// Passive Tailscale address match for this path's actual live socket,
    /// strictly separate from Shaman transport (`#1288`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_match: Option<TailscaleAddressMatch>,
}

impl PathInstance {
    pub fn new(path_id: impl Into<String>, kind: ServingPathKind) -> Self {
        Self {
            path_id: path_id.into(),
            kind,
            this_device_carrier: None,
            remote_carrier: None,
            last_response_age_ms: None,
            latency: PathLatencyReading::Unavailable,
            loss: PathLossReading::Unavailable,
            traffic_counters: None,
            tailscale_match: None,
        }
    }

    pub fn label(&self) -> String {
        let mut parts = vec![self.kind.label().to_owned()];
        if let Some(carrier) = self.this_device_carrier.and_then(RelayLegCarrier::label) {
            parts.push(format!("{carrier} on this device"));
        }
        if let Some(carrier) = self.remote_carrier.and_then(RelayLegCarrier::label) {
            parts.push(format!("{carrier} on remote"));
        }
        parts.join(" · ")
    }

    /// Labels both relay legs with the same `connection_ref` when this path
    /// uses a relay. An unknown far leg always stays `"Unknown"` (`#1279`).
    pub fn relay_leg_labels(&self, connection_ref: &str) -> Option<(String, String)> {
        if !self.kind.is_relay() {
            return None;
        }
        let local = self
            .this_device_carrier
            .and_then(RelayLegCarrier::label)
            .unwrap_or("Unknown");
        let remote = self
            .remote_carrier
            .and_then(RelayLegCarrier::label)
            .unwrap_or("Unknown");
        Some((
            format!("{connection_ref} · Local leg: {local}"),
            format!("{connection_ref} · Far leg: {remote}"),
        ))
    }
}

/// Readiness state of one known backup/standby path on a live connection
/// (`#1248`, `#1280`).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BackupPathState {
    /// Permitted, validated at both ends, and currently healthy on this
    /// connection.
    Ready,
    /// Known backup path awaiting fresh both-ends validation (including after
    /// wake or roam invalidation).
    AwaitingValidation,
    /// Backup path is doubtful, unpermitted, or otherwise not ready.
    #[default]
    #[serde(other)]
    Unavailable,
}

impl BackupPathState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::AwaitingValidation => "Awaiting validation",
            Self::Unavailable => "Not ready",
        }
    }
}

/// One known backup/standby path belonging to a specific live connection, with
/// its own readiness state and independent validation or on-path response age
/// (`#1248`, `#1280`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BackupPathObservation {
    /// Process-local opaque identifier for this backup path instance.
    pub path_id: String,
    pub kind: ServingPathKind,
    /// Carrier on this machine's relay leg, present ONLY where known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub this_device_carrier: Option<RelayLegCarrier>,
    /// Carrier on the remote peer's relay leg, present ONLY where known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_carrier: Option<RelayLegCarrier>,
    pub state: BackupPathState,
    /// Elapsed milliseconds since this backup's own last successful validation
    /// or on-path response, or `None` when not yet validated or invalidated on
    /// wake/roam. Independent of the primary path and never refreshed by
    /// sending a probe or by a local delivery heartbeat (`#1248`, `#1280`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_validation_age_ms: Option<u64>,
    /// Measured smoothed end-to-end latency on this backup path, independent
    /// of the primary path (`#1252`, `#1282`). Withdrawn on invalidation.
    #[serde(default)]
    pub latency: PathLatencyReading,
}

impl BackupPathObservation {
    pub fn ready(path_id: impl Into<String>, kind: ServingPathKind) -> Self {
        Self {
            path_id: path_id.into(),
            kind,
            this_device_carrier: None,
            remote_carrier: None,
            state: BackupPathState::Ready,
            last_validation_age_ms: None,
            latency: PathLatencyReading::Unavailable,
        }
    }

    pub const fn is_ready(&self) -> bool {
        matches!(self.state, BackupPathState::Ready)
    }

    pub fn label(&self) -> String {
        let mut parts = vec![self.kind.label().to_owned()];
        if let Some(carrier) = self.this_device_carrier.and_then(RelayLegCarrier::label) {
            parts.push(format!("{carrier} on this device"));
        }
        if let Some(carrier) = self.remote_carrier.and_then(RelayLegCarrier::label) {
            parts.push(format!("{carrier} on remote"));
        }
        parts.join(" · ")
    }

    pub fn relay_leg_labels(&self, connection_id: &str) -> Option<(String, String)> {
        if !self.kind.is_relay() {
            return None;
        }
        let local = self
            .this_device_carrier
            .and_then(RelayLegCarrier::label)
            .unwrap_or("Unknown");
        let far = self
            .remote_carrier
            .and_then(RelayLegCarrier::label)
            .unwrap_or("Unknown");
        Some((
            format!("{connection_id} · Local leg: {local}"),
            format!("{connection_id} · Far leg: {far}"),
        ))
    }
}

/// One live authenticated connection observed by this process from
/// establishment until actual closure, scoped to a directed pairing (`#1248`,
/// `#1278`, `#1279`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LiveConnectionRecord {
    /// Process-local opaque identifier scoped to this process and directed
    /// pairing. Never reused across replacement connections, even at the same
    /// address.
    pub connection_id: String,
    /// Separate opaque connection identifier agreed by both endpoints over the
    /// authenticated TLS session (`#1297`), preserved through handoff and
    /// replaced on reconnect. Never derived from `connection_id` and never
    /// used as a credential or lookup key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    pub direction: ConnectionDirection,
    /// Full 64-char hex identity fingerprint of the remote/peer machine.
    pub peer_fingerprint: String,
    /// Local alias for an outgoing pairing (`direction == Outgoing`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_alias: Option<String>,
    /// Enrolled peer ID for an incoming pairing (`direction == Incoming`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    /// Actual current primary path instance for this connection, or `None`
    /// when primary path evidence is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<PathInstance>,
    /// Known backup/standby paths belonging to this specific connection,
    /// published atomically alongside `primary`, each with its own readiness
    /// state and independent validation/response age (`#1248`, `#1279`, `#1280`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backups: Vec<BackupPathObservation>,
    /// Whether `backups` represents complete backup evidence for this
    /// connection (`Complete` is required to show `"No backup"`).
    #[serde(default)]
    pub backup_evidence: BackupEvidence,
    pub work_state: ConnectionWorkState,
    /// Active subscriptions currently bound to this connection's lifetime.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscriptions: Vec<BoundSubscription>,
    /// Explicitly labelled missing evidence on this connection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_evidence: Vec<MissingConnectionEvidence>,
}

impl LiveConnectionRecord {
    /// Concise primary path label, explicitly stating when primary path
    /// evidence is missing.
    pub fn primary_label(&self) -> String {
        match &self.primary {
            Some(primary) if primary.kind != ServingPathKind::Unknown => primary.label(),
            _ => "Path unknown".to_owned(),
        }
    }

    /// Currently validated, permitted, ready backup paths on this connection.
    pub fn ready_backups(&self) -> impl Iterator<Item = &BackupPathObservation> {
        self.backups.iter().filter(|b| b.is_ready())
    }

    /// Whether complete evidence establishes that this connection has no ready
    /// backup (`#1279`).
    pub fn has_complete_no_backup(&self) -> bool {
        self.ready_backups().next().is_none() && self.backup_evidence == BackupEvidence::Complete
    }

    /// Concise backup standing label in ordinary English sentence case:
    /// shows ready backups when present, `"No backup"` only on complete
    /// negative evidence, and `"Backup unknown"` when evidence is incomplete.
    pub fn backup_summary_label(&self) -> String {
        let ready: Vec<&BackupPathObservation> = self.ready_backups().collect();
        if ready.len() == 1 {
            format!("Backup ready · {}", ready[0].label())
        } else if ready.len() > 1 {
            format!("{} backups ready", ready.len())
        } else if self.backup_evidence == BackupEvidence::Complete {
            "No backup".to_owned()
        } else {
            "Backup unknown".to_owned()
        }
    }
}

/// One live connection paired with its actual current outer remote socket
/// address and local IP address for local server-side passive correlation
/// (`#1288`, `#1289`). Never serialized on any wire.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveConnectionWithSocket {
    pub record: LiveConnectionRecord,
    pub remote_addr: Option<SocketAddr>,
    pub local_ip: Option<IpAddr>,
}

/// Bounded redacted connectivity history for one enrolled incoming peer
/// (`#1281`). Local loopback administration only; never crosses the Pairing
/// wire.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IncomingPeerHistorySnapshot {
    /// Enrolled peer ID (full identity fingerprint hex) on this Server.
    pub peer_id: String,
    /// Bounded redacted history entries for this peer (<= 32, <= 15 min).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<RedactedHistoryEntry>,
}

/// Coherent, revisioned local connectivity snapshot published over
/// authenticated loopback (`GET /v1/pairing/connectivity/snapshot` and
/// `GET /v1/pairing/connectivity/events`, `#1278`, `#1281`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LocalConnectivitySnapshot {
    /// Process-local epoch identifying one Server lifetime so clients keep a
    /// strict monotonic revision floor across reconnects to the same Server
    /// while accepting revision 1 from a restarted Server (`#1280`).
    #[serde(default)]
    pub server_epoch: u64,
    /// Monotonically increasing revision for this Server process.
    pub revision: u64,
    /// All currently live authenticated connections across both directions
    /// (including idle and draining connections).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<LiveConnectionRecord>,
    /// Passive per-remote connectivity snapshots (attempts, check age,
    /// suppression, redacted history).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remotes: Vec<RemoteConnectivitySnapshot>,
    /// Bounded redacted history snapshots for incoming peers (`#1281`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub incoming_history: Vec<IncomingPeerHistorySnapshot>,
    /// Passive standing of local Tailscale status collection (`#1288`).
    #[serde(default)]
    pub tailscale_status: TailscaleStatusStanding,
    /// Age in milliseconds of the last accepted local Tailscale status sample,
    /// when available (`#1288`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_sample_age_ms: Option<u64>,
    /// Configured freshness TTL in milliseconds for local Tailscale status
    /// samples so desktop clients apply the exact server TTL (`#1288`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_sample_ttl_ms: Option<u64>,
}

/// Shared interruption presentation phase across clients (ADR-0123, ADR-0124).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptionPhase {
    #[default]
    Connected,
    /// 0..1 s: keep last view and disable stale actions immediately, without
    /// showing a banner yet.
    SilentStale,
    /// 1..3 s without usable progress: subdued `"Reconnecting"`.
    Reconnecting,
    /// >= 3 s without a usable connection, or immediate definitive failure.
    Unreachable,
    /// Single session stream silent past threshold on a working connection:
    /// `"Refreshing session"`.
    RefreshingSession,
}

impl InterruptionPhase {
    pub const fn disables_stale_actions(self) -> bool {
        !matches!(self, Self::Connected)
    }

    pub const fn banner_label(self) -> Option<&'static str> {
        match self {
            Self::Connected | Self::SilentStale => None,
            Self::Reconnecting => Some("Reconnecting"),
            Self::Unreachable => Some("Unreachable"),
            Self::RefreshingSession => Some("Refreshing session"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_enforces_15_min_ttl_32_per_remote_and_512_total_with_repeats_and_redaction() {
        let mut history = ConnectivityHistory::default();

        // Consecutive identical events coalesce into repeat_count.
        history.record(
            "secret-workstation.local",
            ConnectivityTransitionKind::Fallback,
            Some(ServingPathKind::DirectTcp),
            RemoteDiagnosticReason::UdpDidNotAnswer,
            1_000,
        );
        history.record(
            "secret-workstation.local",
            ConnectivityTransitionKind::Fallback,
            Some(ServingPathKind::DirectTcp),
            RemoteDiagnosticReason::UdpDidNotAnswer,
            2_500,
        );
        let entries = history.entries_for_remote("secret-workstation.local", 5_500);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].repeat_count, 2);
        assert_eq!(entries[0].elapsed_ms, 3_000);
        let copy = history.redacted_copy(Some("secret-workstation.local"), 5_500);
        assert!(copy.contains("UDP didn't answer"));
        assert!(copy.contains("×2"));
        assert!(!copy.contains("secret-workstation"));
        assert!(!copy.contains("firewall"));

        // Per-remote cap is 32 distinct entries.
        for i in 0..40u64 {
            let reason = if i % 2 == 0 {
                RemoteDiagnosticReason::StalePath
            } else {
                RemoteDiagnosticReason::NetworkChanged
            };
            history.record(
                "secret-workstation.local",
                ConnectivityTransitionKind::PathChanged,
                Some(ServingPathKind::DirectQuic),
                reason,
                10_000 + i * 100,
            );
        }
        assert_eq!(
            history
                .entries_for_remote("secret-workstation.local", 20_000)
                .len(),
            MAX_HISTORY_EVENTS_PER_REMOTE
        );

        // Global cap is 512 entries across many remotes.
        for r in 0..25u32 {
            let remote = format!("remote-host-{r}.corp.internal");
            for i in 0..32u64 {
                let reason = if i % 2 == 0 {
                    RemoteDiagnosticReason::Overload
                } else {
                    RemoteDiagnosticReason::CancelledRace
                };
                history.record(
                    &remote,
                    ConnectivityTransitionKind::Connected,
                    Some(ServingPathKind::DirectQuic),
                    reason,
                    30_000 + u64::from(r) * 1000 + i * 10,
                );
            }
        }
        assert_eq!(history.len(), MAX_HISTORY_EVENTS_TOTAL);
        let all_copy = history.redacted_copy(None, 60_000);
        assert!(!all_copy.contains("corp.internal"));
        assert!(!all_copy.contains("remote-host-"));

        // Clear one remote on removal/identity replacement.
        history.clear_remote("remote-host-24.corp.internal");
        assert!(
            history
                .entries_for_remote("remote-host-24.corp.internal", 60_000)
                .is_empty()
        );

        // 15-minute TTL expiry prunes everything past 900_000 ms.
        let expired = history.all_entries(60_000 + CONNECTIVITY_HISTORY_TTL.as_millis() as u64 + 1);
        assert!(expired.is_empty());

        // Clear all on local identity replacement.
        history.record(
            "laptop",
            ConnectivityTransitionKind::Connected,
            Some(ServingPathKind::DirectQuic),
            RemoteDiagnosticReason::None,
            1_000_000,
        );
        assert_eq!(history.len(), 1);
        history.clear_all();
        assert!(history.is_empty());
    }

    #[test]
    fn active_paths_distinguish_overlapping_connections_and_known_carriers() {
        let mut path = PeerActivePath::new(ServingPathKind::DirectQuic, 2);
        assert_eq!(path.label(), "Direct · QUIC · 2 connections");
        path.kind = ServingPathKind::RelayQuic;
        path.connections = 1;
        path.this_device_carrier = Some(RelayLegCarrier::WebSocket);
        assert_eq!(path.label(), "Relay · QUIC · WebSocket on this device");
    }

    #[test]
    fn udp_bind_status_and_forwarding_warnings_stay_plain_and_accurate() {
        let failed = UdpBindStatus::Failed {
            requested_port: Some(8443),
            reason: "address in use".to_owned(),
        };
        assert!(failed.words().contains("8443"));
        assert!(failed.words().contains("TCP remains available"));

        let equal = UdpBindStatus::Open {
            address: "0.0.0.0:7777".parse().unwrap(),
            tcp_port: 7777,
            explicit: false,
            os_assigned_fallback: false,
        };
        assert!(equal.words().contains("7777"));
        assert!(equal.words().contains("matches TCP port"));
    }

    #[test]
    fn classify_subscription_path_recognizes_actual_streams_only() {
        assert_eq!(
            classify_subscription_path(true, "/v1/sessions/sess-1/events"),
            Some((SubscriptionKind::SessionEvents, Some("sess-1".to_owned())))
        );
        assert_eq!(
            classify_subscription_path(true, "/v1/pairing/proxy/v1/sessions/sess-1/events"),
            Some((SubscriptionKind::SessionEvents, Some("sess-1".to_owned())))
        );
        assert_eq!(
            classify_subscription_path(true, "/v1/pairing/proxy/v1/session-events"),
            Some((SubscriptionKind::GlobalEvents, None))
        );
        assert_eq!(
            classify_subscription_path(true, "/v1/sessions/sess-1/events?after_seq=5"),
            Some((SubscriptionKind::SessionEvents, Some("sess-1".to_owned())))
        );
        assert_eq!(
            classify_subscription_path(true, "/v1/sessions/sub-2/brokered-events"),
            Some((
                SubscriptionKind::BrokeredSubagentEvents,
                Some("sub-2".to_owned())
            ))
        );
        assert_eq!(
            classify_subscription_path(true, "/v1/sessions/sess-3/subagent-tree/events"),
            Some((
                SubscriptionKind::SubagentTreeEvents,
                Some("sess-3".to_owned())
            ))
        );
        assert_eq!(
            classify_subscription_path(true, "/v1/events"),
            Some((SubscriptionKind::GlobalEvents, None))
        );
        assert_eq!(
            classify_subscription_path(true, "/v1/session-events"),
            Some((SubscriptionKind::GlobalEvents, None))
        );
        // Non-GET and ordinary RPC paths must NOT be classified as subscriptions.
        assert_eq!(
            classify_subscription_path(false, "/v1/sessions/sess-1/events"),
            None
        );
        assert_eq!(classify_subscription_path(true, "/v1/sessions"), None);
        assert_eq!(classify_subscription_path(true, "/health"), None);
        assert_eq!(
            classify_subscription_path(true, "/v1/pairing/updates"),
            None
        );
        // Network map topology observation streams MUST NOT count as carrying
        // work or make an idle connection look busy (#1250, #1295).
        assert_eq!(
            classify_subscription_path(true, "/v1/network/topology"),
            None
        );
        assert_eq!(
            classify_subscription_path(true, "/v1/network/topology/events"),
            None
        );
        assert_eq!(
            classify_subscription_path(true, "/v1/pairing/proxy/v1/network/topology/events"),
            None
        );
    }

    #[test]
    fn live_connection_record_labels_missing_primary_and_backup_evidence_explicitly() {
        let rec = LiveConnectionRecord {
            connection_id: "conn-out-1".to_owned(),
            correlation_id: None,
            direction: ConnectionDirection::Outgoing,
            peer_fingerprint: "a".repeat(64),
            remote_alias: Some("Studio".to_owned()),
            peer_id: None,
            primary: None,
            backups: Vec::new(),
            backup_evidence: BackupEvidence::Incomplete,
            work_state: ConnectionWorkState::Idle,
            subscriptions: Vec::new(),
            missing_evidence: vec![
                MissingConnectionEvidence::PrimaryPath,
                MissingConnectionEvidence::Backups,
            ],
        };
        assert_eq!(rec.primary_label(), "Path unknown");
        assert_eq!(rec.backup_summary_label(), "Backup unknown");
        assert!(!rec.has_complete_no_backup());
        let json = serde_json::to_string(&rec).unwrap();
        let decoded: LiveConnectionRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, rec);

        // Complete negative evidence warrants "No backup".
        let complete_none = LiveConnectionRecord {
            backup_evidence: BackupEvidence::Complete,
            missing_evidence: Vec::new(),
            ..rec.clone()
        };
        assert_eq!(complete_none.backup_summary_label(), "No backup");
        assert!(complete_none.has_complete_no_backup());

        // Relay legs share the exact same connection reference and keep unknown far leg unknown.
        let mut relay = PathInstance::new("path-out-1-r2", ServingPathKind::RelayQuic);
        relay.this_device_carrier = Some(RelayLegCarrier::Udp);
        assert_eq!(
            relay.relay_leg_labels("conn-out-1"),
            Some((
                "conn-out-1 · Local leg: UDP".to_owned(),
                "conn-out-1 · Far leg: Unknown".to_owned()
            ))
        );
    }

    #[test]
    fn backup_path_observation_and_heartbeat_round_trip_with_independent_ages() {
        let mut primary = PathInstance::new("path-out-1-r1", ServingPathKind::DirectQuic);
        primary.last_response_age_ms = Some(8_000);
        let backup = BackupPathObservation {
            path_id: "path-out-1-r2".to_owned(),
            kind: ServingPathKind::RelayQuic,
            this_device_carrier: Some(RelayLegCarrier::Udp),
            remote_carrier: None,
            state: BackupPathState::Ready,
            last_validation_age_ms: Some(14_500),
            latency: PathLatencyReading::Measured {
                smoothed_ms: 42,
                sample_age_ms: 5_000,
            },
        };
        assert_eq!(backup.label(), "Relay · QUIC · UDP on this device");
        assert_eq!(backup.state.label(), "Ready");
        assert_eq!(
            BackupPathState::AwaitingValidation.label(),
            "Awaiting validation"
        );
        assert_eq!(BackupPathState::Unavailable.label(), "Not ready");

        let rec = LiveConnectionRecord {
            connection_id: "conn-out-1".to_owned(),
            correlation_id: None,
            direction: ConnectionDirection::Outgoing,
            peer_fingerprint: "b".repeat(64),
            remote_alias: Some("Studio".to_owned()),
            peer_id: None,
            primary: Some(primary),
            backups: vec![backup],
            backup_evidence: BackupEvidence::Complete,
            work_state: ConnectionWorkState::CarryingWork,
            subscriptions: Vec::new(),
            missing_evidence: Vec::new(),
        };
        let json = serde_json::to_string(&rec).unwrap();
        let decoded: LiveConnectionRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, rec);
        assert_eq!(
            decoded.primary.as_ref().unwrap().last_response_age_ms,
            Some(8_000)
        );
        assert_eq!(decoded.backups[0].last_validation_age_ms, Some(14_500));

        let hb = LocalConnectivityHeartbeat { revision: 42 };
        let hb_json = serde_json::to_string(&hb).unwrap();
        let hb_decoded: LocalConnectivityHeartbeat = serde_json::from_str(&hb_json).unwrap();
        assert_eq!(hb_decoded, hb);
    }

    #[test]
    fn history_keeps_independent_connections_separate_and_never_hides_reversals() {
        let mut history = ConnectivityHistory::default();

        // Connections A and B on the same remote both experience identical consecutive
        // carrier changes: they must never be combined into one entry.
        history.record_event(
            "studio",
            ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::CarrierChanged)
                .with_connection_id("conn-out-A")
                .with_path(Some(ServingPathKind::RelayQuic))
                .with_carrier(Some(RelayLegCarrier::WebSocket)),
            1_000,
        );
        history.record_event(
            "studio",
            ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::CarrierChanged)
                .with_connection_id("conn-out-B")
                .with_path(Some(ServingPathKind::RelayQuic))
                .with_carrier(Some(RelayLegCarrier::WebSocket)),
            2_000,
        );
        // Repeat on A after B's independent event coalesces A only (repeat_count == 2), leaving B untouched.
        history.record_event(
            "studio",
            ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::CarrierChanged)
                .with_connection_id("conn-out-A")
                .with_path(Some(ServingPathKind::RelayQuic))
                .with_carrier(Some(RelayLegCarrier::WebSocket)),
            3_000,
        );
        // Reversal on A (WebSocket -> UDP -> WebSocket) must create distinct entries.
        history.record_event(
            "studio",
            ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::CarrierChanged)
                .with_connection_id("conn-out-A")
                .with_path(Some(ServingPathKind::RelayQuic))
                .with_carrier(Some(RelayLegCarrier::Udp)),
            4_000,
        );
        history.record_event(
            "studio",
            ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::CarrierChanged)
                .with_connection_id("conn-out-A")
                .with_path(Some(ServingPathKind::RelayQuic))
                .with_carrier(Some(RelayLegCarrier::WebSocket)),
            5_000,
        );

        let entries = history.entries_for_remote("studio", 10_000);
        // Newest-first: A(WS, x1), A(UDP, x1), A(WS, x2), B(WS, x1)
        assert_eq!(entries.len(), 4);
        let a_entries: Vec<&RedactedHistoryEntry> = entries
            .iter()
            .filter(|e| e.connection_id.as_deref() == Some("conn-out-A"))
            .collect();
        let b_entries: Vec<&RedactedHistoryEntry> = entries
            .iter()
            .filter(|e| e.connection_id.as_deref() == Some("conn-out-B"))
            .collect();
        assert_eq!(a_entries.len(), 3);
        assert_eq!(a_entries[0].carrier, Some(RelayLegCarrier::WebSocket));
        assert_eq!(a_entries[0].repeat_count, 1);
        assert_eq!(a_entries[1].carrier, Some(RelayLegCarrier::Udp));
        assert_eq!(a_entries[1].repeat_count, 1);
        assert_eq!(a_entries[2].carrier, Some(RelayLegCarrier::WebSocket));
        assert_eq!(a_entries[2].repeat_count, 2);

        assert_eq!(b_entries.len(), 1);
        assert_eq!(b_entries[0].carrier, Some(RelayLegCarrier::WebSocket));
        assert_eq!(b_entries[0].repeat_count, 1);
        assert_ne!(a_entries[0].connection_slot, b_entries[0].connection_slot);

        // Intervening pairing-level event breaks coalescing so chronological order is preserved.
        history.record_event(
            "studio",
            ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::AccessChanged)
                .with_reason(RemoteDiagnosticReason::AccessPaused),
            11_000,
        );
        history.record_event(
            "studio",
            ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::CarrierChanged)
                .with_connection_id("conn-out-A")
                .with_path(Some(ServingPathKind::RelayQuic))
                .with_carrier(Some(RelayLegCarrier::WebSocket)),
            12_000,
        );
        let after_access = history.entries_for_remote("studio", 15_000);
        assert_eq!(after_access.len(), 6);
        assert_eq!(after_access[0].repeat_count, 1);
        assert_eq!(
            after_access[1].transition,
            ConnectivityTransitionKind::AccessChanged
        );
    }

    #[test]
    fn history_supports_incoming_peers_replacement_and_shared_global_cap() {
        let mut history = ConnectivityHistory::default();
        history.record_event(
            "studio",
            ConnectivityHistoryEvent::outgoing(ConnectivityTransitionKind::Replaced)
                .with_connection_id("conn-out-A")
                .with_previous_path(Some(ServingPathKind::DirectQuic))
                .with_path(Some(ServingPathKind::DirectTcp))
                .with_replacement_connection_id("conn-out-C"),
            1_000,
        );
        history.record_event(
            "peer-fp-1",
            ConnectivityHistoryEvent::incoming(ConnectivityTransitionKind::BackupReady)
                .with_connection_id("conn-in-1")
                .with_path(Some(ServingPathKind::RelayQuic))
                .with_carrier(Some(RelayLegCarrier::Udp)),
            2_000,
        );

        let outgoing = history.entries_for_remote("studio", 5_000);
        assert_eq!(outgoing.len(), 1);
        assert_eq!(outgoing[0].transition, ConnectivityTransitionKind::Replaced);
        assert_eq!(
            outgoing[0].replacement_connection_id.as_deref(),
            Some("conn-out-C")
        );
        let copy = history.redacted_copy(Some("studio"), 5_000);
        assert!(copy.contains("Replaced"));
        assert!(copy.contains("Direct · QUIC → Direct · TCP"));
        assert!(!copy.contains("studio"));
        assert!(!copy.contains("conn-out-A"));
        assert!(!copy.contains("conn-out-C"));

        let incoming = history.incoming_peer_snapshots(5_000);
        assert_eq!(incoming.len(), 1);
        assert_eq!(incoming[0].peer_id, "peer-fp-1");
        assert_eq!(
            incoming[0].history[0].transition,
            ConnectivityTransitionKind::BackupReady
        );

        history.clear_incoming_peer("peer-fp-1");
        assert!(history.incoming_peer_snapshots(5_000).is_empty());
        assert_eq!(history.entries_for_remote("studio", 5_000).len(), 1);
    }

    #[test]
    fn latency_loss_and_traffic_rate_sampler_distinguish_missing_zero_resets_and_paths() {
        // Latency: fresh vs historical (>30s), measured 0 ms vs awaiting vs unavailable.
        let mut rtt = PathLatencyReading::Measured {
            smoothed_ms: 24,
            sample_age_ms: 5_000,
        };
        assert!(!rtt.is_historical());
        assert_eq!(rtt.label(), "24 ms · 5s ago");
        rtt.advance_age_ms(37_000);
        assert!(rtt.is_historical());
        assert_eq!(rtt.label(), "24 ms · last measured 42s ago");
        assert_eq!(
            PathLatencyReading::Measured {
                smoothed_ms: 0,
                sample_age_ms: 0
            }
            .label(),
            "0 ms · just now"
        );
        assert_eq!(
            PathLatencyReading::AwaitingMeasurement.label(),
            "Awaiting measurement"
        );
        assert_eq!(PathLatencyReading::Unavailable.label(), "Unavailable");

        // Loss: 99 vs 100 eligible packets, measured 0% vs insufficient vs unavailable.
        assert_eq!(
            PathLossReading::from_quic_window(99, 0),
            PathLossReading::InsufficientTraffic {
                eligible_sent_packets: 99
            }
        );
        assert_eq!(
            PathLossReading::from_quic_window(99, 5).label(),
            "Insufficient traffic"
        );
        assert_eq!(
            PathLossReading::from_quic_window(100, 0).label(),
            "0.0% (0/100 packets · 30s)"
        );
        assert_eq!(
            PathLossReading::from_quic_window(100, 3).label(),
            "3.0% (3/100 packets · 30s)"
        );
        assert_eq!(PathLossReading::Unavailable.label(), "Unavailable");

        // Traffic rate sampler: valid elapsed interval, actual dt, counter reset,
        // path/carrier change, and independent connections.
        let make_conn = |id: &str,
                         path_id: &str,
                         kind: ServingPathKind,
                         carrier: Option<RelayLegCarrier>,
                         counters: Option<TransportByteCounters>| {
            let mut primary = PathInstance::new(path_id, kind);
            primary.this_device_carrier = carrier;
            primary.traffic_counters = counters;
            LiveConnectionRecord {
                connection_id: id.to_owned(),
                correlation_id: None,
                direction: ConnectionDirection::Outgoing,
                peer_fingerprint: "a".repeat(64),
                remote_alias: Some("Studio".to_owned()),
                peer_id: None,
                primary: Some(primary),
                backups: Vec::new(),
                backup_evidence: BackupEvidence::Complete,
                work_state: ConnectionWorkState::CarryingWork,
                subscriptions: Vec::new(),
                missing_evidence: Vec::new(),
            }
        };

        let mut sampler = TrafficRateSampler::default();
        // First sample waits for a valid interval; HTTP/2 without counters stays Unavailable.
        let snap1 = vec![
            make_conn(
                "conn-a",
                "path-a-r1",
                ServingPathKind::DirectQuic,
                None,
                Some(TransportByteCounters {
                    bytes_sent: 1_000,
                    bytes_received: 2_000,
                    sampled_at_ms: 1_000,
                }),
            ),
            make_conn(
                "conn-b",
                "path-b-r1",
                ServingPathKind::DirectTcp,
                None,
                None,
            ),
        ];
        sampler.sample_all(1, 0, &snap1);
        assert_eq!(
            sampler.reading_for("conn-a"),
            TrafficRateReading::AwaitingMeasurement
        );
        assert_eq!(
            sampler.reading_for("conn-b"),
            TrafficRateReading::Unavailable
        );

        // Inter-poll SSE arrival: UI clock hasn't moved (fallback_now_ms = 0), but server-side
        // sampled_at_ms advanced by 2.0 s -> exact 2000 B/s tx, 500 B/s rx.
        let snap2 = vec![
            make_conn(
                "conn-a",
                "path-a-r1",
                ServingPathKind::DirectQuic,
                None,
                Some(TransportByteCounters {
                    bytes_sent: 5_000,
                    bytes_received: 3_000,
                    sampled_at_ms: 3_000,
                }),
            ),
            make_conn(
                "conn-b",
                "path-b-r1",
                ServingPathKind::DirectTcp,
                None,
                None,
            ),
        ];
        sampler.sample_all(1, 0, &snap2);
        assert_eq!(
            sampler.reading_for("conn-a"),
            TrafficRateReading::Measured {
                send_bytes_per_sec: 2_000,
                recv_bytes_per_sec: 500,
            }
        );

        // Counter reset (sent dropped below 5000) restarts cleanly to AwaitingMeasurement.
        let snap3 = vec![make_conn(
            "conn-a",
            "path-a-r1",
            ServingPathKind::DirectQuic,
            None,
            Some(TransportByteCounters {
                bytes_sent: 100,
                bytes_received: 3_500,
                sampled_at_ms: 4_000,
            }),
        )];
        sampler.sample_all(1, 0, &snap3);
        assert_eq!(
            sampler.reading_for("conn-a"),
            TrafficRateReading::AwaitingMeasurement
        );

        // Next valid interval computes rate from the post-reset baseline.
        let snap4 = vec![make_conn(
            "conn-a",
            "path-a-r1",
            ServingPathKind::DirectQuic,
            None,
            Some(TransportByteCounters {
                bytes_sent: 1_100,
                bytes_received: 4_500,
                sampled_at_ms: 5_000,
            }),
        )];
        sampler.sample_all(1, 0, &snap4);
        assert_eq!(
            sampler.reading_for("conn-a"),
            TrafficRateReading::Measured {
                send_bytes_per_sec: 1_000,
                recv_bytes_per_sec: 1_000,
            }
        );

        // Path change restarts the rate window cleanly.
        let snap5 = vec![make_conn(
            "conn-a",
            "path-a-r2",
            ServingPathKind::RelayQuic,
            Some(RelayLegCarrier::Udp),
            Some(TransportByteCounters {
                bytes_sent: 2_000,
                bytes_received: 5_000,
                sampled_at_ms: 6_000,
            }),
        )];
        sampler.sample_all(1, 0, &snap5);
        assert_eq!(
            sampler.reading_for("conn-a"),
            TrafficRateReading::AwaitingMeasurement
        );

        // New server_epoch restarts baselines cleanly even if counters continue increasing.
        let snap6 = vec![make_conn(
            "conn-a",
            "path-a-r2",
            ServingPathKind::RelayQuic,
            Some(RelayLegCarrier::Udp),
            Some(TransportByteCounters {
                bytes_sent: 3_000,
                bytes_received: 6_000,
                sampled_at_ms: 7_000,
            }),
        )];
        sampler.sample_all(2, 0, &snap6);
        assert_eq!(
            sampler.reading_for("conn-a"),
            TrafficRateReading::AwaitingMeasurement
        );
    }
}
