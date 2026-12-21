//! Shared presentation models for Serving direct ways, all-peer disclosure,
//! LAN discovery state, passive connection details, and bounded Check
//! connectivity across CLI, TUI, desktop, and thin-client surfaces
//! (Spec #1168 Phase 1, ADRs 0119, 0120, 0124, #1176).
//!
//! Invariants:
//! - Opening connection or serving details is strictly passive: it reads local
//!   observations and never initiates network probes.
//! - Actual TCP listener state, LAN discovery state, Peer/Remote access
//!   (including paused access), and offered ways are presented separately.
//! - Phase 1 makes zero UDP / QUIC availability claims.
//! - Discovery secrets, nonces, tags, and credentials never appear in any
//!   summary, details view, or copyable output.
//! - Compatibility guidance names the side to update and never says "version"
//!   or "floor" (ADR-0078).
//! - A wrong server identity pin fails only that attempt and never reports the
//!   pairing as revoked (ADR-0120).

use std::{collections::HashSet, net::SocketAddr, time::Duration};

use shaman_protocol::{
    ActiveConnectionDetail, BackupEvidence, DirectAddressPolicy, DirectIpEndpoint, DirectPorts,
    EMPTY_CONNECTIVITY_HISTORY_MESSAGE, HostnameProvenance, HostnameSpec, IpProvenance,
    LISTENER_CLOSED_REMEDY as PROTOCOL_LISTENER_CLOSED_REMEDY, ListenerState, LiveConnectionRecord,
    LocalDiscoveryStanding, ManualIpEndpoint, RedactedHistoryEntry, Remote, RemoteAttemptDetail,
    RemoteConnectivitySnapshot, RemoteDiagnosticReason, RemoteHealth, RemoteStatus,
    ServingForwardingWarning, ServingPathKind, ServingSettings, StagedDirectWay, StagedOffer,
    StagedOfferError, StagedOfferInput, StagedWay, UdpBindStatus, UnreachableReason, Way,
    format_check_age, format_elapsed_age,
};

use crate::remote_access::{Barred, RemoteAccess};

/// Shared bounded Check connectivity limits (Spec #1168 Phase 1, ADR-0119).
pub const CHECK_MAX_CONCURRENT_DIRECT_ATTEMPTS: usize = 4;

/// Shared bounded Check connectivity overall deadline (Spec #1168 Phase 1).
pub const CHECK_TOTAL_DEADLINE: Duration = Duration::from_secs(10);

/// Disclosure shown before invite issuance and in serving settings whenever the
/// serving listener is open (ADR-0119, #1068, #1176).
pub const ALL_PEER_DISCLOSURE: &str = "While the serving listener is open, live addresses and \
    hostnames are shared with every enrolled peer, including paused and relay-only peers.";

/// Clarification shown beside the automatic-direct-ways omission control
/// (`--no-addresses` / `/serve` toggle).
pub const OMIT_AUTOMATIC_DIRECT_NOTE: &str = "Leaving automatic direct ways out omits them from \
    this invite alone. To keep addresses private from paired peers, turn off the serving listener.";

/// Stale-invite warning shown when listener bind/port or automatic direct ways
/// change after an invite was issued.
pub const STALE_INVITE_WARNING: &str = "Direct addresses or the serving listener changed since \
    this invite was issued. Regenerate to include the current ways.";

/// Wrong-pin attempt feedback: explicitly distinct from authenticated
/// revocation so a wrong identity never claims the pairing was revoked.
pub const WRONG_PIN_ATTEMPT_MESSAGE: &str = "Wrong server identity on this attempt. The saved \
    pairing is still intact.";

/// Paused-access guidance shown separately from connection state.
pub const PAUSED_ACCESS_REMEDY: &str = "Access is paused on that server. Ask its owner to resume \
    access there.";

/// Confirmed local-network permission denial guidance (ADR-0120, #1175).
pub const LOCAL_NETWORK_PERMISSION_REMEDY: &str = "Local network access is turned off. Allow local \
    network access in Settings to find paired servers on this network.";

/// Shared bounded Check connectivity action label (sentence-cased, ADR-0124).
pub const CHECK_CONNECTIVITY_LABEL: &str = "Check connectivity";

/// Guidance shown when a paired server's direct listener is closed on the
/// serving machine (ordinary English capitalization, ADR-0124, #1163).
pub const LISTENER_CLOSED_REMEDY: &str = PROTOCOL_LISTENER_CLOSED_REMEDY;

/// Label for copying a redacted connectivity history account (ADR-0124).
pub const COPY_REDACTED_HISTORY_LABEL: &str = "Copy redacted history";

/// Label for revealing permitted technical network details on demand (`#1253`, `#1283`).
pub const SHOW_NETWORK_DETAILS_LABEL: &str = "Show network details";

/// Label for hiding and releasing revealed technical network details (`#1253`, `#1283`).
pub const HIDE_NETWORK_DETAILS_LABEL: &str = "Hide network details";

/// Label for copying a redacted diagnostic summary (`#1252`, `#1253`, `#1283`).
pub const COPY_DIAGNOSTICS_LABEL: &str = "Copy diagnostics";

/// Confirmation label after copying redacted diagnostics (`#1283`).
pub const COPIED_DIAGNOSTICS_LABEL: &str = "Copied diagnostics";

/// Age in milliseconds after which an explicit connectivity check is marked
/// stale (`#1252`, `#1283`).
pub const CHECK_STALE_THRESHOLD_MS: u64 = 30_000;

/// Non-identifying category of a saved/offered way (`#1283`).
///
/// Shown by default in the inspector and in redacted diagnostic copies so
/// addresses, technical hostnames, relay URLs, and WSL distro names remain
/// hidden until explicitly revealed.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum OfferedWayCategory {
    Direct,
    Hostname,
    Relay,
    Wsl,
    Unknown,
}

impl OfferedWayCategory {
    pub fn from_way(way: &Way) -> Self {
        match way {
            Way::Direct(_) => Self::Direct,
            Way::Hostname { .. } => Self::Hostname,
            Way::Relay(_) => Self::Relay,
            Way::Wsl { .. } => Self::Wsl,
            Way::Unknown => Self::Unknown,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Direct => "Direct address",
            Self::Hostname => "Hostname",
            Self::Relay => "Relay",
            Self::Wsl => "WSL",
            Self::Unknown => "Saved way",
        }
    }

    /// Formats a safe, non-identifying count summary of offered ways (never
    /// includes IP addresses, hostnames, relay URLs, or WSL distro names).
    pub fn redacted_summary(categories: &[Self]) -> String {
        if categories.is_empty() {
            return "No offered ways recorded".to_owned();
        }
        let mut direct = 0usize;
        let mut hostname = 0usize;
        let mut relay = 0usize;
        let mut wsl = 0usize;
        let mut unknown = 0usize;
        for cat in categories {
            match cat {
                Self::Direct => direct += 1,
                Self::Hostname => hostname += 1,
                Self::Relay => relay += 1,
                Self::Wsl => wsl += 1,
                Self::Unknown => unknown += 1,
            }
        }
        let mut parts = Vec::new();
        if direct > 0 {
            parts.push(if direct == 1 {
                "1 direct address".to_owned()
            } else {
                format!("{direct} direct addresses")
            });
        }
        if hostname > 0 {
            parts.push(if hostname == 1 {
                "1 hostname".to_owned()
            } else {
                format!("{hostname} hostnames")
            });
        }
        if relay > 0 {
            parts.push(if relay == 1 {
                "1 relay".to_owned()
            } else {
                format!("{relay} relays")
            });
        }
        if wsl > 0 {
            parts.push(if wsl == 1 {
                "1 WSL way".to_owned()
            } else {
                format!("{wsl} WSL ways")
            });
        }
        if unknown > 0 {
            parts.push(if unknown == 1 {
                "1 saved way".to_owned()
            } else {
                format!("{unknown} saved ways")
            });
        }
        parts.join(" · ")
    }
}

/// Safe, non-identifying unreachable category derived from [`UnreachableReason`]
/// without retaining relay URLs, account names, WSL distro names, or raw detail
/// strings (`#1283`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExplicitCheckUnreachableKind {
    RelayCapReached,
    RelayDifferentAccounts,
    RelayLoginNeeded,
    WslDistroMissing,
    WslServerStopped,
    WslDistroStopped,
    WslUnavailable,
    Unknown,
}

impl ExplicitCheckUnreachableKind {
    pub fn from_reason(reason: &UnreachableReason) -> Self {
        match reason {
            UnreachableReason::RelayCapReached { .. } => Self::RelayCapReached,
            UnreachableReason::RelayDifferentAccounts { .. } => Self::RelayDifferentAccounts,
            UnreachableReason::RelayLoginNeeded { .. } => Self::RelayLoginNeeded,
            UnreachableReason::WslDistroMissing { .. } => Self::WslDistroMissing,
            UnreachableReason::WslServerStopped { .. } => Self::WslServerStopped,
            UnreachableReason::WslDistroStopped { .. } => Self::WslDistroStopped,
            UnreachableReason::WslUnavailable { .. } => Self::WslUnavailable,
            UnreachableReason::Unknown => Self::Unknown,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::RelayCapReached => "Relay connection limit reached",
            Self::RelayDifferentAccounts => "Relay accounts differ",
            Self::RelayLoginNeeded => "Relay login needed",
            Self::WslDistroMissing => "WSL distribution missing",
            Self::WslServerStopped => "WSL server is stopped",
            Self::WslDistroStopped => "WSL distribution is stopped",
            Self::WslUnavailable => "WSL is unavailable",
            Self::Unknown => "Unavailable",
        }
    }
}

/// Typed, raw-error-free outcome of an explicit bounded connectivity check
/// (`#1283`). Never carries raw error text, addresses, or identifiers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExplicitCheckOutcome {
    /// Explicit check reached the remote. Does NOT establish a live path.
    Reachable,
    /// Passive server snapshot recorded a previous explicit check age without
    /// a local in-window outcome detail.
    Recorded,
    /// Explicit check could not reach the remote.
    Unavailable {
        reason: Option<ExplicitCheckUnreachableKind>,
        wrong_pin: bool,
    },
    /// Authenticated revocation reported by the remote.
    Revoked,
    /// Remote needs an update (ADR-0078: names the side to update).
    NeedsRemoteUpdate,
    /// Local machine needs an update (ADR-0078: names the side to update).
    NeedsLocalUpdate,
    /// Bounded check exceeded its deadline.
    TimedOut,
    /// Check failed for a non-specific transport or local reason.
    Failed,
}

impl ExplicitCheckOutcome {
    pub fn from_health(health: &RemoteHealth) -> Self {
        let reason = health
            .unreachable
            .as_ref()
            .map(ExplicitCheckUnreachableKind::from_reason);
        if health.wrong_pin {
            return Self::Unavailable {
                reason,
                wrong_pin: true,
            };
        }
        match health.status {
            RemoteStatus::Available => Self::Reachable,
            RemoteStatus::Unavailable => Self::Unavailable {
                reason,
                wrong_pin: false,
            },
            RemoteStatus::Revoked => Self::Revoked,
            RemoteStatus::Behind => Self::NeedsRemoteUpdate,
            RemoteStatus::Ahead => Self::NeedsLocalUpdate,
        }
    }

    /// Maps an arbitrary check error message to a safe typed category without
    /// retaining raw error strings, addresses, hostnames, or credentials.
    pub fn from_failure_message(message: &str) -> Self {
        let lower = message.to_ascii_lowercase();
        if lower.contains("timed out") || lower.contains("timeout") || lower.contains("deadline") {
            Self::TimedOut
        } else {
            Self::Failed
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Reachable => "Reachable",
            Self::Recorded => "Checked",
            Self::Unavailable {
                wrong_pin: true, ..
            } => "Wrong server identity on this attempt",
            Self::Unavailable {
                reason: Some(kind), ..
            } => kind.label(),
            Self::Unavailable { .. } => "Unavailable",
            Self::Revoked => "Pairing revoked",
            Self::NeedsRemoteUpdate => "Update the other machine",
            Self::NeedsLocalUpdate => "Update Shaman on this machine",
            Self::TimedOut => "Check timed out",
            Self::Failed => "Check failed",
        }
    }
}

/// Standing of explicit bounded `Check connectivity` for one outgoing pairing,
/// strictly separate from live paths (`#1283`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ExplicitCheckStanding {
    #[default]
    NotRun,
    Checking,
    Completed {
        outcome: ExplicitCheckOutcome,
        age_ms: u64,
        stale: bool,
    },
}

impl ExplicitCheckStanding {
    pub fn completed(outcome: ExplicitCheckOutcome, age_ms: u64) -> Self {
        Self::Completed {
            outcome,
            age_ms,
            stale: age_ms >= CHECK_STALE_THRESHOLD_MS,
        }
    }

    pub const fn is_checking(self) -> bool {
        matches!(self, Self::Checking)
    }

    pub const fn is_stale(self) -> bool {
        matches!(self, Self::Completed { stale: true, .. })
    }

    pub fn label(self) -> String {
        match self {
            Self::NotRun => "Not checked".to_owned(),
            Self::Checking => "Checking connectivity…".to_owned(),
            Self::Completed {
                outcome,
                age_ms,
                stale,
            } => {
                let age = format_elapsed_age(age_ms);
                if stale {
                    format!("Stale check · {} · last checked {age}", outcome.label())
                } else if outcome == ExplicitCheckOutcome::Reachable {
                    format!(
                        "{} · checked {age} (explicit check only; does not establish a live path)",
                        outcome.label()
                    )
                } else {
                    format!("{} · checked {age}", outcome.label())
                }
            }
        }
    }
}

/// Maps a raw attempt label to a safe transport category for redacted
/// diagnostic copy so addresses, hostnames, and raw errors never leak.
pub fn sanitized_attempt_category(raw_label: &str) -> &'static str {
    let lower = raw_label.to_ascii_lowercase();
    if lower.contains("relay") {
        "Relay attempt"
    } else if lower.contains("wsl") {
        "WSL attempt"
    } else if lower.contains("quic") || lower.contains("direct") || lower.contains("tcp") {
        "Direct attempt"
    } else {
        "Connection attempt"
    }
}

/// Scope of a redacted diagnostic copy (`#1252`, `#1283`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RedactedDiagnosticsScope {
    OutgoingPairing,
    IncomingPairing,
    OutgoingConnection,
    IncomingConnection,
}

impl RedactedDiagnosticsScope {
    pub const fn label(self) -> &'static str {
        match self {
            Self::OutgoingPairing => "Outgoing pairing",
            Self::IncomingPairing => "Incoming pairing",
            Self::OutgoingConnection => "Outgoing connection",
            Self::IncomingConnection => "Incoming connection",
        }
    }
}

/// Safe, non-identifying access standing category for redacted diagnostic copy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RedactedAccessCategory {
    Allowed,
    ReadOnly,
    Paused,
    Unknown,
}

impl RedactedAccessCategory {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Allowed => "Allowed",
            Self::ReadOnly => "Read-only",
            Self::Paused => "Paused",
            Self::Unknown => "Access unknown",
        }
    }
}

/// One connection included in a redacted diagnostic copy, keyed only by an
/// ephemeral anonymous reference (`connection-1`, `connection-2`, …).
#[derive(Clone, Debug)]
pub struct RedactedDiagnosticsConnection<'a> {
    pub anonymous_ref: String,
    pub record: &'a LiveConnectionRecord,
    pub ended: bool,
}

/// Allowlisted inputs for user-initiated **Copy diagnostics** (`#1252`, `#1283`).
///
/// Deliberately omits traffic rates, IP addresses, hostnames, relay URLs,
/// interface names, Wi-Fi names, machine aliases, fingerprints, session IDs,
/// subscription IDs, credentials, and raw error strings so copying can never
/// leak them even when technical details are revealed in the inspector.
#[derive(Clone, Debug)]
pub struct RedactedDiagnosticsInput<'a> {
    pub scope: RedactedDiagnosticsScope,
    pub access: RedactedAccessCategory,
    /// `true` when live local connectivity evidence is stale or unavailable,
    /// so absent live paths, attempts, and recovery are reported honestly as
    /// unavailable/unknown rather than `"none"` (`#1283`).
    pub evidence_stale: bool,
    pub connections: Vec<RedactedDiagnosticsConnection<'a>>,
    pub aggregate_backup: Option<ServingPathKind>,
    pub offered_ways: &'a [OfferedWayCategory],
    pub attempts: &'a [RemoteAttemptDetail],
    pub check_standing: ExplicitCheckStanding,
    /// Safe typed recovery/fallback note sourced directly from
    /// [`RemoteConnectivitySnapshot::diagnostic_note`] (`#1283`).
    pub recovery_note: Option<&'a str>,
    pub discovery_standing: LocalDiscoveryStanding,
    pub evidence_limitations: Vec<String>,
    pub history: &'a [RedactedHistoryEntry],
}

/// Formats a user-initiated redacted diagnostic summary using the strict
/// `#1252` / `#1283` allowlist: available latency, estimated loss, measurement
/// ages, transport kinds, anonymous connection references, relative timing,
/// and typed reason categories.
pub fn format_redacted_diagnostics(input: &RedactedDiagnosticsInput<'_>) -> String {
    let mut lines = Vec::new();
    lines.push("Shaman network diagnostics (redacted)".to_owned());
    lines.push(format!("Scope: {}", input.scope.label()));
    lines.push(format!("Access: {}", input.access.label()));

    if input.connections.is_empty() {
        if input.evidence_stale {
            lines.push("Live paths: Unavailable (evidence stale)".to_owned());
        } else {
            lines.push("Live paths: none".to_owned());
        }
    } else {
        for conn in &input.connections {
            let state = if conn.ended { "ended" } else { "live" };
            let primary = conn.record.primary_label();
            let response_age = conn
                .record
                .primary
                .as_ref()
                .and_then(|p| p.last_response_age_ms)
                .map(format_elapsed_age)
                .unwrap_or_else(|| "not observed".to_owned());
            let latency = conn
                .record
                .primary
                .as_ref()
                .map(|p| p.latency.label())
                .unwrap_or_else(|| "Unavailable".to_owned());
            let loss = conn
                .record
                .primary
                .as_ref()
                .map(|p| p.loss.label())
                .unwrap_or_else(|| "Unavailable".to_owned());
            lines.push(format!(
                "Connection {} ({state}): {primary} · last response: {response_age} · latency: {latency} · estimated loss: {loss}",
                conn.anonymous_ref
            ));
            if let Some(primary_path) = &conn.record.primary
                && let Some((local_leg, far_leg)) =
                    primary_path.relay_leg_labels(&conn.anonymous_ref)
            {
                lines.push(format!("  Relay legs: {local_leg}; {far_leg}"));
            }
            if !conn.record.backups.is_empty() {
                for (idx, backup) in conn.record.backups.iter().enumerate() {
                    let age = backup
                        .last_validation_age_ms
                        .map(|ms| format!("validated {}", format_elapsed_age(ms)))
                        .unwrap_or_else(|| backup.state.label().to_owned());
                    lines.push(format!(
                        "  Backup {}: {} · {} · {} · latency: {}",
                        idx + 1,
                        backup.label(),
                        backup.state.label(),
                        age,
                        backup.latency.label()
                    ));
                }
            } else if conn.record.backup_evidence == BackupEvidence::Complete {
                lines.push("  Backup: No backup".to_owned());
            } else {
                lines.push("  Backup: Backup unknown".to_owned());
            }
            for missing in &conn.record.missing_evidence {
                lines.push(format!("  Missing evidence: {}", missing.label()));
            }
        }
    }

    if let Some(agg) = input.aggregate_backup {
        lines.push(format!(
            "Aggregate backup: {} (ownership unknown across connections)",
            agg.label()
        ));
    }

    if matches!(
        input.scope,
        RedactedDiagnosticsScope::OutgoingPairing | RedactedDiagnosticsScope::OutgoingConnection
    ) {
        lines.push(format!(
            "Offered ways: {}",
            OfferedWayCategory::redacted_summary(input.offered_ways)
        ));
        if input.attempts.is_empty() {
            if input.evidence_stale {
                lines.push("Attempts: Unknown (evidence stale)".to_owned());
            } else {
                lines.push("Attempts: none".to_owned());
            }
        } else {
            let categories: Vec<&str> = input
                .attempts
                .iter()
                .map(|a| sanitized_attempt_category(&a.label))
                .collect();
            lines.push(format!("Attempts: {}", categories.join(", ")));
        }
        lines.push(format!("Explicit check: {}", input.check_standing.label()));

        if let Some(note) = input.recovery_note {
            lines.push(format!("Recovery: {note}"));
        } else if input.evidence_stale {
            lines.push("Recovery: Unknown (evidence stale)".to_owned());
        } else {
            lines.push("Recovery: none".to_owned());
        }
    } else {
        lines.push("Explicit check: unavailable for incoming pairings".to_owned());
        lines.push("Recovery: Not tracked on incoming connections".to_owned());
    }

    let mut emitted_limitations: Vec<String> = Vec::new();
    let mut push_limitation = |note: &str| {
        if !emitted_limitations
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(note))
        {
            emitted_limitations.push(note.to_owned());
        }
    };
    let discovery_note = match input.discovery_standing {
        LocalDiscoveryStanding::Active => None,
        LocalDiscoveryStanding::DeniedOrDisabled => {
            Some("Local network discovery is turned off or permission-limited on this machine.")
        }
        LocalDiscoveryStanding::Unavailable => {
            Some("Local discovery evidence is currently unavailable.")
        }
    };
    if let Some(note) = discovery_note {
        push_limitation(note);
    }
    for limitation in &input.evidence_limitations {
        push_limitation(limitation);
    }
    for note in emitted_limitations {
        lines.push(format!("Evidence limitation: {note}"));
    }

    lines.push("Recent changes:".to_owned());
    if input.history.is_empty() {
        lines.push(format!("  {EMPTY_CONNECTIVITY_HISTORY_MESSAGE}"));
    } else {
        for entry in input.history {
            lines.push(format!("  - {}", entry.format_line()));
        }
    }

    lines.join("\n")
}

/// Snapshot of the Serving listener's actual TCP state (Phase 1 makes no UDP
/// claims).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TcpListenerSummary {
    Off,
    Open {
        address: SocketAddr,
        reachable_by_others: bool,
    },
    Failed {
        reason: String,
    },
}

impl TcpListenerSummary {
    pub fn from_listener(listener: &ListenerState) -> Self {
        match listener {
            ListenerState::Off => Self::Off,
            ListenerState::Open { address } => Self::Open {
                address: *address,
                reachable_by_others: listener.reachable_by_others(),
            },
            ListenerState::Failed { reason } => Self::Failed {
                reason: reason.clone(),
            },
        }
    }

    pub fn is_open_reachable(&self) -> bool {
        matches!(
            self,
            Self::Open {
                reachable_by_others: true,
                ..
            }
        )
    }

    /// Concise passive sentence describing the actual TCP listener without any
    /// UDP claims.
    pub fn words(&self) -> String {
        match self {
            Self::Off => "off".to_owned(),
            Self::Open {
                address,
                reachable_by_others: true,
            } => format!("listening on TCP {address}"),
            Self::Open {
                address,
                reachable_by_others: false,
            } => format!("listening on TCP {address} (this machine only)"),
            Self::Failed { reason } => format!("failed to listen on TCP: {reason}"),
        }
    }
}

/// Passive LAN discovery state on a Serving Server. Never carries any
/// discovery secret, nonce, or tag.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServingDiscoveryState {
    /// Serving itself is turned off.
    ServingOff,
    /// `serving.discovery` is set to `false`: direct connections stay
    /// available, LAN advertising is off.
    OffBySetting,
    /// `serving.discovery` is enabled, but the serving TCP listener is off or
    /// unreachable from other machines.
    WaitingForListener,
    /// `serving.discovery` is enabled and the listener is open, but no peer is
    /// enrolled yet.
    WaitingForPeers,
    /// `serving.discovery` is enabled, the listener is open, and peers are
    /// enrolled, waiting on coordinated Phase 1 cutover to publish on LAN.
    StagedReady,
    /// Actively advertising on eligible LAN interfaces (post-cutover).
    Advertising,
}

impl ServingDiscoveryState {
    /// Computes the passive discovery state from Serving settings, actual TCP
    /// listener state, peer count (`None` when peer count could not be read),
    /// and whether live LAN publication is active.
    pub fn of(
        settings: &ServingSettings,
        listener: &ListenerState,
        peer_count: Option<usize>,
        live_publishing_enabled: bool,
    ) -> Self {
        if !settings.enabled {
            return Self::ServingOff;
        }
        if !settings.discovery {
            return Self::OffBySetting;
        }
        if !listener.reachable_by_others() {
            return Self::WaitingForListener;
        }
        if peer_count == Some(0) {
            return Self::WaitingForPeers;
        }
        if live_publishing_enabled {
            Self::Advertising
        } else {
            Self::StagedReady
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Self::ServingOff => "off (serving is off)",
            Self::OffBySetting => "off (direct connections stay available)",
            Self::WaitingForListener => "inactive (serving listener is not open on the network)",
            Self::WaitingForPeers => "idle (no paired peers yet)",
            Self::StagedReady => "enabled (ready for local network advertising)",
            Self::Advertising => "advertising for paired peers on the local network",
        }
    }
}

/// Passive local summary of how this machine serves: actual TCP & UDP
/// listeners, bind diagnostics, forwarding warnings, discovery state,
/// configured hostnames, relays, peer count, and all-peer disclosure notice.
/// Strictly local and passive (never dials, never exposes discovery secrets).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PassiveServingSummary {
    pub serving_enabled: bool,
    pub tcp_listener: TcpListenerSummary,
    pub udp_listener: UdpBindStatus,
    pub forwarding_warnings: Vec<ServingForwardingWarning>,
    pub discovery: ServingDiscoveryState,
    pub configured_hostnames: Vec<String>,
    pub serving_relays: Vec<String>,
    /// Enrolled peer count, or `None` if reading peers failed locally.
    pub peer_count: Option<usize>,
    pub disclosure: Option<&'static str>,
}

impl PassiveServingSummary {
    pub fn of(
        settings: &ServingSettings,
        listener: &ListenerState,
        serving_relays: Vec<String>,
        peer_count: Option<usize>,
        live_publishing_enabled: bool,
    ) -> Self {
        Self::with_udp(
            settings,
            listener,
            UdpBindStatus::Off,
            Vec::new(),
            serving_relays,
            peer_count,
            live_publishing_enabled,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_udp(
        settings: &ServingSettings,
        listener: &ListenerState,
        udp_listener: UdpBindStatus,
        forwarding_warnings: Vec<ServingForwardingWarning>,
        serving_relays: Vec<String>,
        peer_count: Option<usize>,
        live_publishing_enabled: bool,
    ) -> Self {
        let tcp_listener = TcpListenerSummary::from_listener(listener);
        let discovery =
            ServingDiscoveryState::of(settings, listener, peer_count, live_publishing_enabled);
        let disclosure =
            (settings.enabled && tcp_listener.is_open_reachable()).then_some(ALL_PEER_DISCLOSURE);
        Self {
            serving_enabled: settings.enabled,
            tcp_listener,
            udp_listener,
            forwarding_warnings,
            discovery,
            configured_hostnames: settings.hostnames.clone(),
            serving_relays,
            peer_count,
            disclosure,
        }
    }

    /// Formats the passive local Serving summary for `shaman server status`.
    /// Never dials and never prints discovery material.
    pub fn cli_status_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let state = if self.serving_enabled { "on" } else { "off" };
        let peers_label = match self.peer_count {
            Some(1) => "1 paired peer".to_owned(),
            Some(count) => format!("{count} paired peers"),
            None => "peer count unavailable".to_owned(),
        };
        lines.push(format!("Serving: {state} ({peers_label})"));
        lines.push(format!("TCP listener: {}", self.tcp_listener.words()));
        if self.udp_listener != UdpBindStatus::Off {
            lines.push(format!("UDP listener: {}", self.udp_listener.words()));
        }
        for warning in &self.forwarding_warnings {
            lines.push(format!("Warning: {}", warning.message()));
        }
        lines.push(format!("LAN discovery: {}", self.discovery.words()));
        let hostnames = if self.configured_hostnames.is_empty() {
            "none".to_owned()
        } else {
            self.configured_hostnames.join(", ")
        };
        lines.push(format!("Configured hostnames: {hostnames}"));
        let relays = if self.serving_relays.is_empty() {
            "none".to_owned()
        } else {
            self.serving_relays.join(", ")
        };
        lines.push(format!("Serving relays: {relays}"));
        if let Some(disclosure) = self.disclosure {
            lines.push(format!("Disclosure: {disclosure}"));
        }
        lines
    }
}

/// Fingerprint of the live direct-way inputs captured when an invite is issued,
/// used to detect when an issued invite has become stale after listener or
/// address changes while keeping the issued invite string itself fixed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectOfferFingerprint {
    pub listener_tcp: Option<SocketAddr>,
    pub automatic_ips: Vec<SocketAddr>,
    pub configured_hostnames: Vec<String>,
}

impl DirectOfferFingerprint {
    pub fn new(
        listener: &ListenerState,
        mut automatic_ips: Vec<SocketAddr>,
        configured_hostnames: Vec<String>,
    ) -> Self {
        automatic_ips.sort_unstable();
        automatic_ips.dedup();
        let listener_tcp = match listener {
            ListenerState::Open { address } if listener.reachable_by_others() => Some(*address),
            _ => None,
        };
        Self {
            listener_tcp,
            automatic_ips,
            configured_hostnames,
        }
    }
}

/// Tracks a single fixed issued invite string across copy, QR, and interactive
/// delivery, detecting staleness when live addresses or listener state change
/// after issuance so the user can explicitly regenerate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FixedIssuedInvite {
    invite: String,
    issued_against: DirectOfferFingerprint,
    included_automatic_direct: bool,
}

impl FixedIssuedInvite {
    pub fn new(
        invite: String,
        issued_against: DirectOfferFingerprint,
        included_automatic_direct: bool,
    ) -> Self {
        Self {
            invite,
            issued_against,
            included_automatic_direct,
        }
    }

    /// Exact fixed invite string shared verbatim across copy, QR, and
    /// interactive delivery until explicitly regenerated.
    pub fn invite(&self) -> &str {
        &self.invite
    }

    /// Whether live addresses or listener state have drifted since issuance.
    /// An invite that omitted automatic direct ways is only stale if the
    /// listener closed or changed port while direct ways depended on it.
    pub fn is_stale(&self, current: &DirectOfferFingerprint) -> bool {
        if self.included_automatic_direct {
            &self.issued_against != current
        } else {
            self.issued_against.listener_tcp != current.listener_tcp
        }
    }

    /// Warning text shown when [`Self::is_stale`] is true.
    pub fn stale_warning(&self, current: &DirectOfferFingerprint) -> Option<&'static str> {
        self.is_stale(current).then_some(STALE_INVITE_WARNING)
    }
}

/// Provenance of one way shown in a staged invite draft or passive remote
/// details view.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentedWayOrigin {
    AutomaticIp,
    ManualIp,
    ConfiguredHostname,
    InviteOnlyHostname,
    Relay,
    Wsl,
}

impl PresentedWayOrigin {
    pub fn label(self) -> &'static str {
        match self {
            Self::AutomaticIp => "automatic address",
            Self::ManualIp => "manual address",
            Self::ConfiguredHostname => "configured hostname",
            Self::InviteOnlyHostname => "invite-only hostname",
            Self::Relay => "relay",
            Self::Wsl => "WSL",
        }
    }
}

/// One materialized way in a staged invite offer preview.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PresentedOfferedWay {
    pub address: String,
    pub origin: PresentedWayOrigin,
}

/// Staged invite offer draft replacing per-IP checkboxes with a single toggle
/// to omit automatic direct ways, while supporting configured names,
/// invite-only names, manual IP endpoints, relays, and WSL opt-in / WSL-only
/// rules (Spec #1168 Phase 1, ADR-0119, #1176).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StagedInviteDraft {
    pub listener: ListenerState,
    pub automatic_ips: Vec<SocketAddr>,
    pub configured_hostnames: Vec<HostnameSpec>,
    /// Equivalent to `--no-addresses`: omits automatic listener IPs and
    /// configured persistent hostnames from this invite alone.
    pub omit_automatic_direct: bool,
    pub invite_only_hostnames: Vec<HostnameSpec>,
    pub manual_ips: Vec<ManualIpEndpoint>,
    pub relays: Vec<String>,
    pub wsl_port: Option<u32>,
    /// `None` follows the opt-in rule (pre-selected only when WSL is the sole
    /// enabled way); `Some(bool)` is an explicit user override.
    pub wsl_choice: Option<bool>,
}

impl StagedInviteDraft {
    /// Parses and adds an invite-only direct hostname (`HOST` or `HOST:PORT`).
    pub fn add_invite_only_hostname(&mut self, raw: &str) -> Result<(), String> {
        let spec = HostnameSpec::parse(raw).map_err(|err| err.to_string())?;
        if self
            .invite_only_hostnames
            .iter()
            .any(|existing| existing.canonical_key() == spec.canonical_key())
        {
            return Err(format!("{spec} is already listed in this invite."));
        }
        self.invite_only_hostnames.push(spec);
        Ok(())
    }

    /// Parses and adds an explicit manual IP endpoint (`IP:PORT` or `[IPV6]:PORT`).
    pub fn add_manual_ip(&mut self, raw: &str) -> Result<(), String> {
        let ep = ManualIpEndpoint::parse(raw, DirectAddressPolicy::STANDARD)
            .map_err(|err| err.to_string())?;
        if self
            .manual_ips
            .iter()
            .any(|existing| existing.key() == ep.key())
        {
            return Err(format!("{ep} is already listed in this invite."));
        }
        self.manual_ips.push(ep);
        Ok(())
    }

    /// Whether the WSL way is selected under the opt-in / WSL-only rule.
    pub fn wsl_selected(&self) -> bool {
        if self.wsl_port.is_none() {
            return false;
        }
        let has_other_offerable = self.has_automatic_direct_candidates()
            || !self.invite_only_hostnames.is_empty()
            || !self.manual_ips.is_empty()
            || !self.relays.is_empty();
        self.wsl_choice.unwrap_or(!has_other_offerable)
    }

    /// Whether the open listener currently has eligible automatic IPs or
    /// configured hostnames.
    pub fn has_automatic_direct_candidates(&self) -> bool {
        self.open_listener_ports().is_some()
            && (!self.eligible_automatic_ips().is_empty() || !self.configured_hostnames.is_empty())
    }

    /// Open listener's actual TCP port when listening on a network-reachable
    /// address.
    pub fn open_listener_ports(&self) -> Option<DirectPorts> {
        match &self.listener {
            ListenerState::Open { address } if self.listener.reachable_by_others() => {
                DirectPorts::from_tcp(address.port()).ok()
            }
            _ => None,
        }
    }

    /// Eligible automatic IPs normalized under `DirectAddressPolicy::STANDARD`
    /// and stamped with the open listener's actual TCP port.
    pub fn eligible_automatic_ips(&self) -> Vec<DirectIpEndpoint> {
        let Some(ports) = self.open_listener_ports() else {
            return Vec::new();
        };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for addr in &self.automatic_ips {
            let mut stamped = *addr;
            stamped.set_port(ports.tcp.get());
            if let Ok(ep) = DirectIpEndpoint::new(
                stamped,
                None,
                IpProvenance::Automatic,
                DirectAddressPolicy::STANDARD,
            ) && seen.insert(ep.key())
            {
                out.push(ep);
            }
        }
        out.sort_by_key(DirectIpEndpoint::key);
        out
    }

    /// Disclosure notice required before issuance whenever the serving listener
    /// is open on the network.
    pub fn disclosure_notice(&self) -> Option<&'static str> {
        self.open_listener_ports().map(|_| ALL_PEER_DISCLOSURE)
    }

    /// Builds the validated [`StagedOffer`] by delegating directly to
    /// [`StagedOffer::build`] (never truncating).
    pub fn build_offer(&self) -> Result<StagedOffer, StagedOfferError> {
        let input = StagedOfferInput {
            listener_ports: self.open_listener_ports(),
            automatic_ips: self
                .eligible_automatic_ips()
                .into_iter()
                .map(|ep| ep.tcp_socket_addr())
                .collect(),
            persistent_hostnames: self.configured_hostnames.clone(),
            omit_automatic_direct: self.omit_automatic_direct,
            invite_only_hostnames: self.invite_only_hostnames.clone(),
            manual_ips: self.manual_ips.clone(),
            relays: self.relays.clone(),
            wsl_port: self.wsl_selected().then_some(self.wsl_port).flatten(),
            policy: DirectAddressPolicy::STANDARD,
        };
        StagedOffer::build(&input)
    }

    /// Projects [`Self::build_offer`] into display-ready offered ways with
    /// provenance labels.
    pub fn materialize_ways(&self) -> Result<Vec<PresentedOfferedWay>, StagedOfferError> {
        let offer = self.build_offer()?;
        Ok(offer
            .ways
            .into_iter()
            .map(|way| match way {
                StagedWay::Direct(StagedDirectWay::Ip(ip)) => PresentedOfferedWay {
                    address: ip.to_string(),
                    origin: match ip.provenance {
                        IpProvenance::Automatic => PresentedWayOrigin::AutomaticIp,
                        IpProvenance::Manual => PresentedWayOrigin::ManualIp,
                    },
                },
                StagedWay::Direct(StagedDirectWay::Hostname(host)) => PresentedOfferedWay {
                    address: host.to_string(),
                    origin: match host.provenance {
                        HostnameProvenance::Persistent => PresentedWayOrigin::ConfiguredHostname,
                        HostnameProvenance::InviteOnly => PresentedWayOrigin::InviteOnlyHostname,
                    },
                },
                StagedWay::Relay(relay) => PresentedOfferedWay {
                    address: relay,
                    origin: PresentedWayOrigin::Relay,
                },
                StagedWay::Wsl { port } => PresentedOfferedWay {
                    address: Way::Wsl { port }.to_string(),
                    origin: PresentedWayOrigin::Wsl,
                },
            })
            .collect())
    }
}

/// Passive browsing-side LAN discovery state (never contains discovery secrets
/// or unpaired device lists).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowsingDiscoveryState {
    /// LAN discovery browsing is staged off until cutover.
    StagedOff,
    /// Actively listening for paired servers on the local network.
    Browsing,
    /// Idle (for example no paired servers eligible for LAN discovery).
    Idle,
    /// Device has no network path.
    Offline,
    /// OS confirmed local network permission is denied; offer Settings remedy.
    PermissionDenied,
}

impl BrowsingDiscoveryState {
    pub fn words(self) -> &'static str {
        match self {
            Self::StagedOff => "not active yet",
            Self::Browsing => "looking for paired servers on the local network",
            Self::Idle => "idle",
            Self::Offline => "offline",
            Self::PermissionDenied => "local network access denied",
        }
    }

    pub fn remedy(self) -> Option<&'static str> {
        matches!(self, Self::PermissionDenied).then_some(LOCAL_NETWORK_PERMISSION_REMEDY)
    }
}

/// Passive per-way standing in remote connection details.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentedWayStanding {
    /// Opening details is passive: not checked since details opened or since
    /// the last network/pairing/way change expired prior check evidence.
    NotChecked,
    /// Explicit bounded Check connectivity is currently running.
    Checking,
    /// Way answered an explicit check or authenticated request.
    Answering,
    /// Way did not answer the check.
    NotAnswering,
    /// A server answered with a different identity pin: attempt failed alone,
    /// saved pairing remains intact (never says "revoked").
    WrongPin,
    /// Relay requires a login on this device before use.
    LoginNeeded,
    /// Relay login on this device belongs to another account.
    OtherAccount,
}

impl PresentedWayStanding {
    pub fn words(self) -> &'static str {
        match self {
            Self::NotChecked => "not checked",
            Self::Checking => "checking…",
            Self::Answering => "answering",
            Self::NotAnswering => "not answering",
            Self::WrongPin => "wrong server identity",
            Self::LoginNeeded => "login needed",
            Self::OtherAccount => "under another account",
        }
    }
}

/// Actionable remedy surfaced beside passive connection details.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectivityRemedy {
    LogInAtRelay { relay: String, message: String },
    AddRelay { relay: String, message: String },
    OpenLocalNetworkSettings { message: String },
    ResumePausedAccess { message: String },
    WrongPinAttempt { message: String },
    UpdateRemote { message: String },
    UpdateHere { message: String },
    ListenerClosed { message: String },
}

impl ConnectivityRemedy {
    pub fn message(&self) -> &str {
        match self {
            Self::LogInAtRelay { message, .. }
            | Self::AddRelay { message, .. }
            | Self::OpenLocalNetworkSettings { message }
            | Self::ResumePausedAccess { message }
            | Self::WrongPinAttempt { message }
            | Self::UpdateRemote { message }
            | Self::UpdateHere { message }
            | Self::ListenerClosed { message } => message,
        }
    }
}

/// One way displayed inside passive remote connection details.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PresentedWay {
    pub address: String,
    pub origin: PresentedWayOrigin,
    pub standing: PresentedWayStanding,
    pub remedy: Option<ConnectivityRemedy>,
}

/// Passive connection status of a paired Remote, strictly separated from its
/// access grant and never using the words "version" or "floor".
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteConnectionState {
    Connected,
    Unreachable,
    Revoked,
    RemoteNeedsUpdate,
    ThisSideNeedsUpdate,
}

impl RemoteConnectionState {
    pub fn from_status(status: RemoteStatus) -> Self {
        match status {
            RemoteStatus::Available => Self::Connected,
            RemoteStatus::Unavailable => Self::Unreachable,
            RemoteStatus::Revoked => Self::Revoked,
            RemoteStatus::Behind => Self::RemoteNeedsUpdate,
            RemoteStatus::Ahead => Self::ThisSideNeedsUpdate,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Connected => "Connected",
            Self::Unreachable => "Unreachable",
            Self::Revoked => "Revoked",
            Self::RemoteNeedsUpdate => "Update Shaman there",
            Self::ThisSideNeedsUpdate => "Update Shaman here",
        }
    }
}

/// What an outgoing paired Server has granted this machine for reading its
/// network observations, shown separately from ordinary access and from
/// connection disclosure (Spec #1276 Phase 3, #1290).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReceivedNetworkReadGrant {
    /// The paired Server granted `network:read` to this machine.
    Granted,
    /// This machine's access on that Server is paused, so it cannot read
    /// network observations.
    Paused,
    /// The paired Server has not granted `network:read` (either withheld or
    /// unsupported).
    NotGranted,
}

impl ReceivedNetworkReadGrant {
    pub fn of(remote: &Remote) -> Self {
        match remote.grant() {
            Some(grant) if grant.is_paused() => Self::Paused,
            Some(grant) if grant.reads_network() => Self::Granted,
            _ => Self::NotGranted,
        }
    }

    pub const fn status_line(self) -> &'static str {
        match self {
            Self::Granted => "Network read: granted",
            Self::Paused => "Network read: paused",
            Self::NotGranted => "Network read: not granted",
        }
    }
}

/// Access standing of a paired Remote, shown independently of whether the
/// connection is up (so "Connected" and "Access paused" coexist cleanly).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PresentedAccess {
    pub label: String,
    pub paused: bool,
    pub remedy: Option<String>,
    /// Received `network:read` grant from this outgoing paired Server.
    pub network_read: ReceivedNetworkReadGrant,
    /// Pre-formatted status line for the received `network:read` grant.
    pub network_read_status: &'static str,
    /// Local and confirmed effective connection sharing state for this
    /// outgoing directed pairing, kept separate from read access (#1291).
    pub sharing: crate::paired_peers::PresentedNetworkSharing,
}

impl PresentedAccess {
    pub fn of(remote: &Remote) -> Self {
        let access = RemoteAccess::of(remote);
        let network_read = ReceivedNetworkReadGrant::of(remote);
        let network_read_status = network_read.status_line();
        match access.barred() {
            Some(Barred::Paused) => Self {
                label: "Access paused".to_owned(),
                paused: true,
                remedy: Some(PAUSED_ACCESS_REMEDY.to_owned()),
                network_read,
                network_read_status,
                sharing: crate::paired_peers::PresentedNetworkSharing::of(
                    &remote.network_sharing,
                    &remote.name,
                    true,
                ),
            },
            _ => Self {
                label: access
                    .summary()
                    .unwrap_or_else(|| "Access unknown".to_owned()),
                paused: false,
                remedy: None,
                network_read,
                network_read_status,
                sharing: crate::paired_peers::PresentedNetworkSharing::of(
                    &remote.network_sharing,
                    &remote.name,
                    false,
                ),
            },
        }
    }
}

/// One timeline item presented in a connection inspector's "Recent changes"
/// section across desktop and iPhone (`#1252`, `#1253`, `#1281`).
///
/// Strictly built from redacted [`RedactedHistoryEntry`] records so it never
/// contains remote/peer names, addresses, hostnames, fingerprints, credentials,
/// or raw error text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PresentedHistoryEvent {
    /// Stable monotonic sequence ID for selecting an event while the graph
    /// stays live.
    pub sequence: u64,
    /// Relative age at snapshot time (e.g. `"12s ago"`, `"just now"`).
    pub age: String,
    /// Short sentence-case transition heading (e.g. `"Path changed"`).
    pub title: String,
    /// Single-line timeline row summary including age, path/carrier, known
    /// reason, and repeat count.
    pub summary: String,
    /// Plain-English explanation shown when the reader selects this event.
    pub explanation: String,
    /// Known reason label when present (`None` when unknown or not applicable).
    pub reason: Option<String>,
    /// Repeat count for coalesced consecutive equivalent events (`>= 1`).
    pub repeat_count: u32,
    /// Process-local opaque connection ID when scoped to one connection.
    pub connection_id: Option<String>,
    /// Process-local opaque ID of the replacement connection when this event
    /// is a replacement.
    pub replacement_connection_id: Option<String>,
    /// `true` when this event applies to the pairing as a whole (such as local
    /// access, compatibility, or an explicit check) rather than one connection.
    pub is_pairing_level: bool,
}

impl PresentedHistoryEvent {
    pub fn from_entry(entry: &RedactedHistoryEntry) -> Self {
        use shaman_protocol::{ConnectivityTransitionKind, RelayLegCarrier};

        let sequence = entry.sequence;
        let age = shaman_protocol::format_elapsed_age(entry.elapsed_ms);
        let title = entry.transition.label().to_owned();
        let reason =
            (entry.reason != RemoteDiagnosticReason::None).then(|| entry.reason.label().to_owned());
        let path_desc = match (entry.previous_path, entry.path) {
            (Some(prev), Some(next)) if prev != next => {
                Some(format!("{} → {}", prev.label(), next.label()))
            }
            (_, Some(path)) => Some(path.label().to_owned()),
            (Some(prev), None) => Some(prev.label().to_owned()),
            (None, None) => None,
        };
        let carrier_desc = entry
            .carrier
            .and_then(RelayLegCarrier::label)
            .map(str::to_owned);

        let mut summary_parts = vec![age.clone(), title.clone()];
        if let Some(path) = &path_desc {
            summary_parts.push(path.clone());
        }
        if let Some(carrier) = &carrier_desc {
            summary_parts.push(carrier.clone());
        }
        if let Some(reason_label) = &reason {
            summary_parts.push(reason_label.clone());
        }
        if entry.repeat_count > 1 {
            summary_parts.push(format!("×{}", entry.repeat_count));
        }
        let summary = summary_parts.join(" · ");

        let mut explanation = match entry.transition {
            ConnectivityTransitionKind::Connected => match &path_desc {
                Some(path) => format!("Connection established over {path}."),
                None => "Connection established.".to_owned(),
            },
            ConnectivityTransitionKind::PathChanged => match &path_desc {
                Some(path) => format!("Active path changed ({path})."),
                None => "Active path changed on this connection.".to_owned(),
            },
            ConnectivityTransitionKind::BackupReady => match &path_desc {
                Some(path) => format!("Validated backup became ready on {path}."),
                None => "A validated backup became ready on this connection.".to_owned(),
            },
            ConnectivityTransitionKind::BackupLost => match &path_desc {
                Some(path) => format!("Validated backup on {path} is no longer ready."),
                None => "A validated backup lost readiness on this connection.".to_owned(),
            },
            ConnectivityTransitionKind::CarrierChanged => match &carrier_desc {
                Some(carrier) => format!(
                    "Local relay leg switched carrier to {carrier} while keeping this path."
                ),
                None => "Local relay carrier changed while keeping this path.".to_owned(),
            },
            ConnectivityTransitionKind::Fallback => match &path_desc {
                Some(path) => format!("Fell back to {path}."),
                None => "Connection fell back to another transport.".to_owned(),
            },
            ConnectivityTransitionKind::UdpSuppressed => {
                "Preferring TCP on this network after UDP did not answer.".to_owned()
            }
            ConnectivityTransitionKind::Interruption => {
                "Connection progress was interrupted.".to_owned()
            }
            ConnectivityTransitionKind::Recovered => match &path_desc {
                Some(path) => format!("Connection recovered over {path}."),
                None => "Connection recovered.".to_owned(),
            },
            ConnectivityTransitionKind::Replaced => {
                "Connection was replaced by a separate connection.".to_owned()
            }
            ConnectivityTransitionKind::CheckCompleted => {
                "An explicit connectivity check completed for this pairing.".to_owned()
            }
            ConnectivityTransitionKind::BindFailed => {
                "Local UDP socket could not bind for direct transport.".to_owned()
            }
            ConnectivityTransitionKind::AccessChanged => {
                "Local access permissions changed for this pairing.".to_owned()
            }
            ConnectivityTransitionKind::Incompatible => {
                "One side needs an update before this pairing can continue.".to_owned()
            }
            ConnectivityTransitionKind::Disconnected => match &path_desc {
                Some(path) => format!("Connection closed (last path: {path})."),
                None => "Connection closed.".to_owned(),
            },
            ConnectivityTransitionKind::Unknown => "A connectivity change was recorded.".to_owned(),
        };

        if let Some(reason_label) = &reason {
            explanation.push_str(&format!(" Reason: {reason_label}."));
        }
        if entry.repeat_count > 1 {
            explanation.push_str(&format!(" Repeated {} times.", entry.repeat_count));
        }

        Self {
            sequence,
            age,
            title,
            summary,
            explanation,
            reason,
            repeat_count: entry.repeat_count.max(1),
            connection_id: entry.connection_id.clone(),
            replacement_connection_id: entry.replacement_connection_id.clone(),
            is_pairing_level: entry.connection_id.is_none(),
        }
    }
}

/// Returns whether `kind` is a genuine pairing-level local event (applicable
/// across the pairing rather than scoped to one connection instance).
/// Connection-scoped transitions (`Connected`, `Disconnected`, `PathChanged`,
/// `BackupReady`, `BackupLost`, `CarrierChanged`, `Fallback`, `Interruption`,
/// `Recovered`, `Replaced`) must NEVER bleed across independent connections.
const fn is_pairing_level_transition(kind: shaman_protocol::ConnectivityTransitionKind) -> bool {
    use shaman_protocol::ConnectivityTransitionKind;
    matches!(
        kind,
        ConnectivityTransitionKind::CheckCompleted
            | ConnectivityTransitionKind::AccessChanged
            | ConnectivityTransitionKind::Incompatible
            | ConnectivityTransitionKind::BindFailed
            | ConnectivityTransitionKind::UdpSuppressed
    )
}

/// Filters a pairing's redacted history to the chronological timeline for one
/// inspected `connection_id` (oldest first), including genuine pairing-level
/// local access, check, and compatibility events while strictly excluding
/// connection-scoped events from other or unscoped connections (`#1252`,
/// `#1253`, `#1281`).
pub fn connection_timeline(
    history: &[RedactedHistoryEntry],
    connection_id: &str,
) -> Vec<PresentedHistoryEvent> {
    let mut matching: Vec<&RedactedHistoryEntry> = history
        .iter()
        .filter(|entry| {
            entry.connection_id.as_deref() == Some(connection_id)
                || (entry.connection_id.is_none() && is_pairing_level_transition(entry.transition))
        })
        .collect();
    // Order chronologically: oldest first by monotonic Server-assigned sequence.
    matching.sort_by_key(|entry| entry.sequence);
    matching
        .into_iter()
        .map(PresentedHistoryEvent::from_entry)
        .collect()
}

/// Passive details snapshot for one paired Remote across TUI `/connect`,
/// desktop details, and thin-client device screen (ADR-0124, #1176, #1190).
///
/// Strictly separates the path carrying selected work, overlapping
/// connections, validated backups, attempts in progress, check age, access,
/// offered ways, and bounded redacted history. Never exposes discovery secrets
/// and never performs network I/O on construction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PassiveRemoteDetails {
    pub name: String,
    pub connection: RemoteConnectionState,
    pub access: PresentedAccess,
    pub discovery: BrowsingDiscoveryState,
    pub ways: Vec<PresentedWay>,
    pub checking: bool,
    pub remedies: Vec<ConnectivityRemedy>,
    /// Path currently carrying selected work, separate from offered ways.
    pub selected_work_path: Option<ServingPathKind>,
    /// All active connections, distinguishing overlapping connections.
    pub connections: Vec<ActiveConnectionDetail>,
    /// Validated standby backup path (present only after end-to-end validation).
    pub validated_backup: Option<ServingPathKind>,
    /// Attempts currently in progress, separate from active connections.
    pub attempts: Vec<RemoteAttemptDetail>,
    /// Formatted age of the last explicit check (`None` when not checked or expired).
    pub last_check_age: Option<String>,
    /// Whether per-network/per-destination UDP suppression is active.
    pub udp_suppressed: bool,
    /// Typed diagnostic note (e.g. `"UDP didn't answer"` without guessing why).
    pub diagnostic_note: Option<String>,
    /// Bounded redacted history lines for this remote.
    pub history: Vec<RedactedHistoryEntry>,
    /// Clipboard-ready redacted history account.
    pub redacted_history_copy: String,
}

/// Cost of maintaining a live standby, even for a settled session.
pub const BACKUP_COST: &str = "Keeping a backup uses data and battery, including on cellular. The relay can see when it is active.";

pub fn incoming_details(
    peer_id: &str,
    live: &[shaman_protocol::LiveConnectionRecord],
    history: &[RedactedHistoryEntry],
) -> String {
    let mut lines = vec!["Incoming connections".to_owned()];
    for connection in live
        .iter()
        .filter(|c| c.peer_id.as_deref() == Some(peer_id))
    {
        lines.push(format!(
            "{} · {}",
            connection.primary_label(),
            connection.work_state.detail_label()
        ));
        if let Some((here, there)) = connection
            .primary
            .as_ref()
            .and_then(|p| p.relay_leg_labels("Relay"))
        {
            lines.extend([here, there]);
        }
        lines.push(connection.backup_summary_label());
    }
    if lines.len() == 1 {
        lines.push("No live connection observed".into());
    }
    lines.push("Recent history".into());
    lines.extend(history.iter().map(RedactedHistoryEntry::format_line));
    if history.is_empty() {
        lines.push(PassiveRemoteDetails::empty_history_message().into());
    }
    lines.join("\n")
}

/// Each relay leg can change carrier independently.
pub fn connection_label(connection: &ActiveConnectionDetail) -> String {
    let mut label = connection.label();
    if connection.path == ServingPathKind::RelayQuic {
        if connection
            .this_device_carrier
            .and_then(|c| c.label())
            .is_none()
        {
            label.push_str(" · This device: Unknown");
        }
        if connection.remote_carrier.and_then(|c| c.label()).is_none() {
            label.push_str(" · Remote: Unknown");
        }
    }
    label
}

impl PassiveRemoteDetails {
    pub fn validated_backup_label(&self) -> Option<String> {
        self.validated_backup
            .map(|path| format!("{} · {BACKUP_COST}", path.label()))
    }

    /// Enriches passive remote details with live local observations from the
    /// pairing core (selected work path, overlapping connections, attempts,
    /// check age, UDP suppression, and bounded redacted history).
    pub fn with_observation(mut self, obs: &RemoteConnectivitySnapshot) -> Self {
        self.selected_work_path = obs.selected_work_path;
        self.connections = obs.connections.clone();
        self.validated_backup = obs.validated_backup;
        self.attempts = obs.attempts.clone();
        self.last_check_age = obs.last_check_age_ms.map(|age| {
            use shaman_protocol::WayCheck;
            let mut summary = format_check_age(age);
            for (index, check) in obs.way_checks.iter().enumerate() {
                let outcome = match check {
                    WayCheck::Answered => "Answered",
                    WayCheck::NoAnswer => "No answer",
                    WayCheck::WrongIdentity => "Different identity",
                    WayCheck::Skipped => "Not attempted",
                };
                summary.push_str(&format!("\nWay {} · {outcome}", index + 1));
            }
            summary
        });
        self.udp_suppressed = obs.udp_suppressed;
        self.diagnostic_note = obs.diagnostic_note();
        self.history = obs.history.clone();
        self.redacted_history_copy = obs.effective_redacted_history_copy();
        if obs.diagnostic_reason == Some(RemoteDiagnosticReason::ListenerClosed)
            && !self
                .remedies
                .iter()
                .any(|remedy| matches!(remedy, ConnectivityRemedy::ListenerClosed { .. }))
        {
            self.remedies.push(ConnectivityRemedy::ListenerClosed {
                message: LISTENER_CLOSED_REMEDY.to_owned(),
            });
        }
        self
    }

    /// Whether more than one active connection exists for this remote
    /// (including same-kind overlapping connections).
    pub fn has_overlapping_connections(&self) -> bool {
        self.connections.iter().map(|c| c.connections).sum::<u32>() > 1
    }

    /// Core-owned empty history message shared across clients.
    pub fn empty_history_message() -> &'static str {
        EMPTY_CONNECTIVITY_HISTORY_MESSAGE
    }

    /// Passive CLI status lines for this paired remote: separates selected work
    /// path, overlapping active connections, validated backup, attempts, check
    /// age, offered ways, access standing, diagnostics/remedies, and bounded
    /// redacted history without initiating any network I/O (ADR-0124, #1190).
    pub fn cli_status_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        lines.push(format!(
            "Remote {}: {} · Access: {}",
            self.name,
            self.connection.label(),
            self.access.label
        ));
        lines.push(format!(
            "  {} · {} · {}",
            self.access.network_read_status,
            self.access.sharing.local_label,
            self.access.sharing.status_line
        ));
        if let Some(warning) = &self.access.sharing.pending_withdrawal_warning {
            lines.push(format!("  Warning: {warning}"));
        }
        let carrying = self
            .selected_work_path
            .map(|path| path.label())
            .unwrap_or("Idle");
        lines.push(format!("  Carrying selected work: {carrying}"));
        if self.has_overlapping_connections() {
            let active: Vec<String> = self
                .connections
                .iter()
                .map(ActiveConnectionDetail::label)
                .collect();
            lines.push(format!("  Active connections: {}", active.join("; ")));
        }
        if let Some(backup) = self.validated_backup_label() {
            lines.push(format!("  Validated backup: {backup}"));
        }
        if !self.attempts.is_empty() {
            let attempts: Vec<&str> = self.attempts.iter().map(|a| a.label.as_str()).collect();
            lines.push(format!("  Attempts: {}", attempts.join(", ")));
        }
        if let Some(age) = &self.last_check_age {
            lines.push(format!("  {age}"));
        }
        let offered = if self.ways.is_empty() {
            "none".to_owned()
        } else {
            self.ways
                .iter()
                .map(|w| w.address.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        lines.push(format!("  Offered ways: {offered}"));
        if let Some(note) = &self.diagnostic_note {
            lines.push(format!("  Note: {note}"));
        }
        for remedy in &self.remedies {
            let text = match remedy {
                ConnectivityRemedy::ResumePausedAccess { message }
                | ConnectivityRemedy::OpenLocalNetworkSettings { message }
                | ConnectivityRemedy::LogInAtRelay { message, .. }
                | ConnectivityRemedy::AddRelay { message, .. }
                | ConnectivityRemedy::UpdateRemote { message }
                | ConnectivityRemedy::UpdateHere { message }
                | ConnectivityRemedy::ListenerClosed { message }
                | ConnectivityRemedy::WrongPinAttempt { message } => message.as_str(),
            };
            if self.diagnostic_note.as_deref() != Some(text) {
                lines.push(format!("  Remedy: {text}"));
            }
        }
        for line in self.redacted_history_copy.lines() {
            lines.push(format!("  {line}"));
        }
        lines
    }

    /// Builds passive remote details from locally known state alone.
    pub fn from_local(
        remote: &Remote,
        discovery: BrowsingDiscoveryState,
        ways: Vec<PresentedWay>,
        unreachable_reason: Option<&UnreachableReason>,
        checking: bool,
    ) -> Self {
        let connection = RemoteConnectionState::from_status(remote.status);
        let access = PresentedAccess::of(remote);
        let mut remedies = Vec::new();

        if access.paused {
            remedies.push(ConnectivityRemedy::ResumePausedAccess {
                message: PAUSED_ACCESS_REMEDY.to_owned(),
            });
        }
        if let Some(remedy) = discovery.remedy() {
            remedies.push(ConnectivityRemedy::OpenLocalNetworkSettings {
                message: remedy.to_owned(),
            });
        }
        match connection {
            RemoteConnectionState::RemoteNeedsUpdate => {
                remedies.push(ConnectivityRemedy::UpdateRemote {
                    message: format!(
                        "{} runs an older Shaman. Update Shaman there to connect.",
                        remote.name
                    ),
                });
            }
            RemoteConnectionState::ThisSideNeedsUpdate => {
                remedies.push(ConnectivityRemedy::UpdateHere {
                    message: format!(
                        "Update Shaman on this machine to connect to {}.",
                        remote.name
                    ),
                });
            }
            _ => {}
        }
        if let Some(UnreachableReason::RelayLoginNeeded { relay }) = unreachable_reason {
            remedies.push(ConnectivityRemedy::LogInAtRelay {
                relay: relay.clone(),
                message: format!(
                    "Log in at {relay} to reach {} through this relay.",
                    remote.name
                ),
            });
        }
        for way in &ways {
            if let Some(remedy) = &way.remedy
                && !remedies.contains(remedy)
            {
                remedies.push(remedy.clone());
            }
        }

        Self {
            name: remote.name.clone(),
            connection,
            access,
            discovery,
            ways,
            checking,
            remedies,
            selected_work_path: None,
            connections: Vec::new(),
            validated_backup: None,
            attempts: Vec::new(),
            last_check_age: None,
            udp_suppressed: false,
            diagnostic_note: None,
            history: Vec::new(),
            redacted_history_copy: RemoteConnectivitySnapshot::format_redacted_history_copy(&[]),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use shaman_protocol::{PeerGrantPreset, PostureCeiling};

    use super::*;

    fn sample_remote(status: RemoteStatus, paused: bool) -> Remote {
        Remote {
            edit_revision: Default::default(),
            name: "workstation".to_owned(),
            ways: vec![
                Way::Direct("192.168.1.20:7777".parse().unwrap()),
                Way::Relay("https://relay.example.com".to_owned()),
            ],
            fingerprint: "a".repeat(64),
            status,
            icon: None,
            capabilities: Some(if paused {
                Vec::new()
            } else {
                PeerGrantPreset::Operate.grant().capabilities().to_vec()
            }),
            posture_ceiling: Some(PostureCeiling::Routine),
            identity: None,
            network_sharing: Default::default(),
        }
    }

    #[test]
    fn staged_invite_draft_omits_automatic_ways_preserves_extras_relays_and_wsl_opt_in() {
        let open = ListenerState::Open {
            address: "[::]:7777".parse().unwrap(),
        };
        let mut draft = StagedInviteDraft {
            listener: open.clone(),
            automatic_ips: vec![
                "192.168.1.20:7777".parse().unwrap(),
                "[fe80::1]:7777".parse().unwrap(), // link-local filtered
                "169.254.1.2:7777".parse().unwrap(), // IPv4 link-local filtered
            ],
            configured_hostnames: vec![HostnameSpec::parse("Box.Example").unwrap()],
            omit_automatic_direct: false,
            invite_only_hostnames: vec![HostnameSpec::parse("Edge.Example:443").unwrap()],
            manual_ips: vec![
                ManualIpEndpoint::parse("198.51.100.10:8443", DirectAddressPolicy::STANDARD)
                    .unwrap(),
            ],
            relays: vec!["https://relay.example.com".to_owned()],
            wsl_port: Some(0x5348_0001),
            wsl_choice: None, // opt-in when other ways exist
        };
        assert!(!draft.wsl_selected());
        assert_eq!(draft.disclosure_notice(), Some(ALL_PEER_DISCLOSURE));

        let ways = draft.materialize_ways().unwrap();
        let labels: Vec<(&str, PresentedWayOrigin)> = ways
            .iter()
            .map(|w| (w.address.as_str(), w.origin))
            .collect();
        assert_eq!(
            labels,
            vec![
                ("192.168.1.20:7777", PresentedWayOrigin::AutomaticIp),
                ("Box.Example:7777", PresentedWayOrigin::ConfiguredHostname),
                ("198.51.100.10:8443", PresentedWayOrigin::ManualIp),
                ("Edge.Example:443", PresentedWayOrigin::InviteOnlyHostname),
                ("https://relay.example.com", PresentedWayOrigin::Relay),
            ]
        );

        // Omitting automatic direct ways drops automatic IPs & configured hostnames
        // while keeping invite-only hostnames, manual IPs, and relays.
        draft.omit_automatic_direct = true;
        let omitted = draft.materialize_ways().unwrap();
        assert_eq!(
            omitted
                .iter()
                .map(|w| (w.address.as_str(), w.origin))
                .collect::<Vec<_>>(),
            vec![
                ("198.51.100.10:8443", PresentedWayOrigin::ManualIp),
                ("Edge.Example:443", PresentedWayOrigin::InviteOnlyHostname),
                ("https://relay.example.com", PresentedWayOrigin::Relay),
            ]
        );

        // Hostname-only invite works when listener is open and automatic IPs are absent/omitted.
        let hostname_only = StagedInviteDraft {
            listener: open,
            omit_automatic_direct: true,
            invite_only_hostnames: vec![HostnameSpec::parse("desk.local").unwrap()],
            ..Default::default()
        };
        assert_eq!(
            hostname_only.materialize_ways().unwrap(),
            vec![PresentedOfferedWay {
                address: "desk.local:7777".to_owned(),
                origin: PresentedWayOrigin::InviteOnlyHostname,
            }]
        );

        // WSL-only invite automatically selects WSL when listener is off and no relays exist.
        let wsl_only = StagedInviteDraft {
            listener: ListenerState::Off,
            wsl_port: Some(0x5348_0001),
            ..Default::default()
        };
        assert!(wsl_only.wsl_selected());
        assert_eq!(wsl_only.disclosure_notice(), None);
        assert_eq!(
            wsl_only.materialize_ways().unwrap(),
            vec![PresentedOfferedWay {
                address: Way::Wsl { port: 0x5348_0001 }.to_string(),
                origin: PresentedWayOrigin::Wsl,
            }]
        );

        // No usable ways fails locally with clear guidance.
        let empty = StagedInviteDraft {
            listener: ListenerState::Off,
            ..Default::default()
        };
        assert_eq!(empty.materialize_ways(), Err(StagedOfferError::NoUsableWay));

        // Listener off rejects explicit manual direct ways.
        let closed_manual = StagedInviteDraft {
            listener: ListenerState::Off,
            invite_only_hostnames: vec![HostnameSpec::parse("edge.example:443").unwrap()],
            ..Default::default()
        };
        assert_eq!(
            closed_manual.materialize_ways(),
            Err(StagedOfferError::ListenerClosedForManualDirectWays)
        );
    }

    #[test]
    fn fixed_issued_invite_is_identical_across_delivery_methods_and_detects_staleness() {
        let initial = DirectOfferFingerprint::new(
            &ListenerState::Open {
                address: "[::]:7777".parse().unwrap(),
            },
            vec!["192.168.1.20:7777".parse().unwrap()],
            vec!["box.example".to_owned()],
        );
        let fixed =
            FixedIssuedInvite::new("shaman-v2-FIXEDINVITE".to_owned(), initial.clone(), true);
        assert_eq!(fixed.invite(), "shaman-v2-FIXEDINVITE");
        assert!(!fixed.is_stale(&initial));
        assert!(fixed.stale_warning(&initial).is_none());

        // Address change after issuance marks the invite stale without mutating its fixed string.
        let moved = DirectOfferFingerprint::new(
            &ListenerState::Open {
                address: "[::]:7777".parse().unwrap(),
            },
            vec!["10.0.0.8:7777".parse().unwrap()],
            vec!["box.example".to_owned()],
        );
        assert!(fixed.is_stale(&moved));
        assert!(fixed.stale_warning(&moved).is_some());
        assert_eq!(fixed.invite(), "shaman-v2-FIXEDINVITE");
    }

    #[test]
    fn passive_serving_summary_shows_tcp_discovery_disclosure_and_no_udp_or_secrets() {
        let settings = ServingSettings {
            enabled: true,
            listener: true,
            port: 7777,
            udp_port: shaman_protocol::ServingUdpPort::Auto,
            bind_address: "::".parse().unwrap(),
            relays: vec!["https://relay.example.com".to_owned()],
            hostnames: vec!["Workstation.Example".to_owned()],
            discovery: true,
        };
        let listener = ListenerState::Open {
            address: "[::]:7777".parse::<SocketAddr>().unwrap(),
        };
        let summary = PassiveServingSummary::of(
            &settings,
            &listener,
            vec!["https://relay.example.com".to_owned()],
            Some(2),
            false,
        );
        let text = summary.cli_status_lines().join("\n");
        assert!(text.contains("2 paired peers"));
        assert!(text.contains("listening on TCP [::]:7777"));
        assert!(text.contains("LAN discovery: enabled"));
        assert!(text.contains("Workstation.Example"));
        assert!(text.contains("including paused and relay-only peers"));
        assert!(!text.to_ascii_lowercase().contains("udp"));
        assert!(!text.to_ascii_lowercase().contains("quic"));
        assert!(!text.to_ascii_lowercase().contains("secret"));

        // When peer count cannot be fetched, report unavailable rather than 0 paired peers.
        let unknown_peers = PassiveServingSummary::of(
            &settings,
            &listener,
            vec!["https://relay.example.com".to_owned()],
            None,
            false,
        );
        let unknown_text = unknown_peers.cli_status_lines().join("\n");
        assert!(unknown_text.contains("peer count unavailable"));
        assert!(!unknown_text.contains("0 paired peers"));
    }

    #[test]
    fn passive_remote_details_separates_connected_from_paused_access_and_handles_remedies_and_wrong_pin()
     {
        let paused_connected = sample_remote(RemoteStatus::Available, true);
        let details = PassiveRemoteDetails::from_local(
            &paused_connected,
            BrowsingDiscoveryState::PermissionDenied,
            vec![
                PresentedWay {
                    address: "192.168.1.20:7777".to_owned(),
                    origin: PresentedWayOrigin::AutomaticIp,
                    standing: PresentedWayStanding::WrongPin,
                    remedy: Some(ConnectivityRemedy::WrongPinAttempt {
                        message: WRONG_PIN_ATTEMPT_MESSAGE.to_owned(),
                    }),
                },
                PresentedWay {
                    address: "https://relay.example.com".to_owned(),
                    origin: PresentedWayOrigin::Relay,
                    standing: PresentedWayStanding::LoginNeeded,
                    remedy: Some(ConnectivityRemedy::LogInAtRelay {
                        relay: "https://relay.example.com".to_owned(),
                        message: "Log in at https://relay.example.com".to_owned(),
                    }),
                },
            ],
            None,
            false,
        );
        assert_eq!(details.connection, RemoteConnectionState::Connected);
        assert!(details.access.paused);
        assert_eq!(details.access.label, "Access paused");
        let remedy_messages: Vec<&str> = details
            .remedies
            .iter()
            .map(ConnectivityRemedy::message)
            .collect();
        let combined = remedy_messages.join("\n");
        assert!(combined.contains("Local network access is turned off"));
        assert!(combined.contains("Wrong server identity on this attempt"));
        assert!(!combined.to_ascii_lowercase().contains("revoked"));
        assert!(!combined.to_ascii_lowercase().contains("udp"));

        // Compatibility remedies never mention "version" or "floor".
        for status in [RemoteStatus::Behind, RemoteStatus::Ahead] {
            let incompatible = sample_remote(status, false);
            let info = PassiveRemoteDetails::from_local(
                &incompatible,
                BrowsingDiscoveryState::Idle,
                Vec::new(),
                None,
                false,
            );
            let out = info
                .remedies
                .iter()
                .map(ConnectivityRemedy::message)
                .collect::<Vec<_>>()
                .join("\n")
                .to_ascii_lowercase();
            assert!(!out.contains("version"), "must not say version: {out}");
            assert!(!out.contains("floor"), "must not say floor: {out}");
        }
    }

    #[test]
    fn phase_2_serving_udp_diagnostics_and_remote_observation_distinguish_paths_and_redact_history()
    {
        let settings = ServingSettings {
            enabled: true,
            listener: true,
            port: 7777,
            udp_port: shaman_protocol::ServingUdpPort::Auto,
            bind_address: "::".parse().unwrap(),
            relays: Vec::new(),
            hostnames: vec!["workstation.example".to_owned()],
            discovery: true,
        };
        let listener = ListenerState::Open {
            address: "[::]:7777".parse::<SocketAddr>().unwrap(),
        };
        let failed = PassiveServingSummary::with_udp(
            &settings,
            &listener,
            UdpBindStatus::Failed {
                requested_port: Some(8888),
                reason: "address in use".to_owned(),
            },
            vec![ServingForwardingWarning::ExplicitUdpBindFailed {
                requested_port: 8888,
                reason: "address in use".to_owned(),
            }],
            Vec::new(),
            Some(1),
            false,
        );
        let cli = failed.cli_status_lines().join("\n");
        assert!(cli.contains("UDP listener: failed to bind fixed UDP port 8888"));
        assert!(cli.contains("TCP remains available"));
        assert!(cli.contains("Warning: Fixed serving.udpPort 8888"));

        let remote = sample_remote(RemoteStatus::Available, false);
        let obs = RemoteConnectivitySnapshot {
            remote: "studio".to_owned(),
            selected_work_path: Some(ServingPathKind::DirectQuic),
            connections: vec![
                ActiveConnectionDetail {
                    path: ServingPathKind::DirectQuic,
                    connections: 1,
                    carrying_selected_work: true,
                    this_device_carrier: None,
                    remote_carrier: None,
                },
                ActiveConnectionDetail {
                    path: ServingPathKind::DirectTcp,
                    connections: 1,
                    carrying_selected_work: false,
                    this_device_carrier: None,
                    remote_carrier: None,
                },
            ],
            validated_backup: Some(ServingPathKind::RelayQuic),
            attempts: vec![RemoteAttemptDetail {
                label: "Trying direct HTTP/3".to_owned(),
            }],
            way_checks: Vec::new(),
            last_check_age_ms: Some(15_000),
            udp_suppressed: true,
            network_report: None,
            diagnostic_reason: Some(RemoteDiagnosticReason::UdpDidNotAnswer),
            history: vec![RedactedHistoryEntry {
                elapsed_ms: 4_000,
                remote_slot: 1,
                transition: shaman_protocol::ConnectivityTransitionKind::UdpSuppressed,
                path: Some(ServingPathKind::DirectTcp),
                reason: RemoteDiagnosticReason::UdpDidNotAnswer,
                repeat_count: 2,
                ..Default::default()
            }],
            redacted_history_copy: String::new(),
        };
        let details = PassiveRemoteDetails::from_local(
            &remote,
            BrowsingDiscoveryState::Browsing,
            Vec::new(),
            None,
            false,
        )
        .with_observation(&obs);
        assert_eq!(
            details.selected_work_path,
            Some(ServingPathKind::DirectQuic)
        );
        assert_eq!(details.connections.len(), 2);
        let status = details.cli_status_lines().join("\n");
        assert!(status.contains("Validated backup: Relay · QUIC"));
        assert!(status.contains("uses data and battery"));
        assert!(status.contains("cellular"));
        assert_eq!(details.last_check_age.as_deref(), Some("Checked 15s ago"));
        let note = details.diagnostic_note.as_deref().expect("UDP note");
        assert!(note.contains(shaman_protocol::UDP_DID_NOT_ANSWER), "{note}");
        assert!(!note.to_ascii_lowercase().contains("firewall"), "{note}");
        assert!(details.redacted_history_copy.contains("UDP didn't answer"));
        assert!(!details.redacted_history_copy.contains("studio"));
        assert!(!details.redacted_history_copy.contains("192.168."));
    }

    #[test]
    fn outgoing_remote_shows_received_network_read_grant_separate_from_disclosure() {
        let mut granted = sample_remote(RemoteStatus::Available, false);
        granted.capabilities = Some(vec![
            shaman_protocol::PeerCapability::SessionsRead,
            shaman_protocol::PeerCapability::NetworkRead,
        ]);
        let access = PresentedAccess::of(&granted);
        assert_eq!(access.network_read, ReceivedNetworkReadGrant::Granted);
        assert_eq!(access.network_read_status, "Network read: granted");
        assert_eq!(access.sharing.local_label, "Local sharing: off");
        assert_eq!(
            access.sharing.status_line,
            "Connection sharing: Private on this machine"
        );

        let mut not_granted = sample_remote(RemoteStatus::Available, false);
        not_granted.capabilities = Some(
            shaman_protocol::PeerGrantPreset::Full
                .unreviewed_grant()
                .capabilities()
                .to_vec(),
        );
        let access = PresentedAccess::of(&not_granted);
        assert_eq!(access.network_read, ReceivedNetworkReadGrant::NotGranted);
        assert_eq!(access.network_read_status, "Network read: not granted");

        let mut older_server = sample_remote(RemoteStatus::Available, false);
        older_server.capabilities = None;
        older_server.posture_ceiling = None;
        let access = PresentedAccess::of(&older_server);
        assert_eq!(access.network_read, ReceivedNetworkReadGrant::NotGranted);

        let paused = sample_remote(RemoteStatus::Available, true);
        let access = PresentedAccess::of(&paused);
        assert_eq!(access.network_read, ReceivedNetworkReadGrant::Paused);
        assert_eq!(access.network_read_status, "Network read: paused");
        assert!(access.paused);
    }

    #[test]
    fn unknown_relay_legs_are_not_inferred_from_a_quic_path() {
        let path = ActiveConnectionDetail {
            path: ServingPathKind::RelayQuic,
            connections: 1,
            carrying_selected_work: true,
            this_device_carrier: None,
            remote_carrier: None,
        };
        let label = connection_label(&path);
        assert_eq!(label.matches("Unknown").count(), 2);
        assert!(!label.contains("WebSocket"));
    }

    #[test]
    fn connection_timeline_filters_independent_connections_and_orders_chronologically() {
        use shaman_protocol::{ConnectivityTransitionKind, RelayLegCarrier};

        // Stored newest-first as returned by `ConnectivityHistory::entries_for_remote`.
        let entries = vec![
            RedactedHistoryEntry {
                sequence: 4,
                remote_slot: 1,
                connection_id: Some("conn-out-A".to_owned()),
                connection_slot: Some(1),
                transition: ConnectivityTransitionKind::Replaced,
                previous_path: Some(ServingPathKind::RelayQuic),
                path: Some(ServingPathKind::DirectTcp),
                replacement_connection_id: Some("conn-out-C".to_owned()),
                repeat_count: 1,
                elapsed_ms: 5_000,
                ..Default::default()
            },
            RedactedHistoryEntry {
                sequence: 3,
                remote_slot: 1,
                connection_id: None,
                transition: ConnectivityTransitionKind::CheckCompleted,
                repeat_count: 1,
                elapsed_ms: 15_000,
                ..Default::default()
            },
            RedactedHistoryEntry {
                sequence: 2,
                remote_slot: 1,
                connection_id: Some("conn-out-B".to_owned()),
                connection_slot: Some(2),
                transition: ConnectivityTransitionKind::BackupLost,
                path: Some(ServingPathKind::RelayQuic),
                reason: RemoteDiagnosticReason::ValidationFailure,
                repeat_count: 1,
                elapsed_ms: 25_000,
                ..Default::default()
            },
            RedactedHistoryEntry {
                sequence: 1,
                remote_slot: 1,
                connection_id: Some("conn-out-A".to_owned()),
                connection_slot: Some(1),
                transition: ConnectivityTransitionKind::CarrierChanged,
                path: Some(ServingPathKind::RelayQuic),
                carrier: Some(RelayLegCarrier::WebSocket),
                reason: RemoteDiagnosticReason::StalePath,
                repeat_count: 2,
                elapsed_ms: 40_000,
                ..Default::default()
            },
        ];

        let timeline_a = connection_timeline(&entries, "conn-out-A");
        assert_eq!(timeline_a.len(), 3);
        assert_eq!(timeline_a[0].sequence, 1);
        assert_eq!(timeline_a[0].title, "Carrier changed");
        assert!(timeline_a[0].summary.contains("40s ago"));
        assert!(timeline_a[0].summary.contains("WebSocket"));
        assert!(timeline_a[0].summary.contains("stale path"));
        assert!(timeline_a[0].summary.contains("×2"));
        assert!(timeline_a[0].explanation.contains("Repeated 2 times."));

        assert_eq!(timeline_a[1].sequence, 3);
        assert!(timeline_a[1].is_pairing_level);
        assert_eq!(timeline_a[1].title, "Check completed");

        assert_eq!(timeline_a[2].sequence, 4);
        assert_eq!(timeline_a[2].title, "Replaced");
        assert_eq!(
            timeline_a[2].replacement_connection_id.as_deref(),
            Some("conn-out-C")
        );
        assert_eq!(
            timeline_a[2].explanation,
            "Connection was replaced by a separate connection."
        );
        assert!(!timeline_a[2].explanation.contains("conn-out-C"));

        // Connection B must see its own event + pairing-level event, never A's events.
        let timeline_b = connection_timeline(&entries, "conn-out-B");
        assert_eq!(timeline_b.len(), 2);
        assert_eq!(timeline_b[0].sequence, 2);
        assert_eq!(timeline_b[0].title, "Backup lost");
        assert_eq!(timeline_b[1].sequence, 3);
    }

    #[test]
    fn connection_timeline_never_bleeds_unscoped_connection_events_across_connections() {
        use shaman_protocol::ConnectivityTransitionKind;

        let entries = vec![
            RedactedHistoryEntry {
                sequence: 6,
                remote_slot: 1,
                connection_id: None,
                transition: ConnectivityTransitionKind::AccessChanged,
                reason: RemoteDiagnosticReason::AccessPaused,
                repeat_count: 1,
                elapsed_ms: 1_000,
                ..Default::default()
            },
            RedactedHistoryEntry {
                sequence: 5,
                remote_slot: 1,
                connection_id: None,
                transition: ConnectivityTransitionKind::PathChanged,
                path: Some(ServingPathKind::RelayQuic),
                reason: RemoteDiagnosticReason::NetworkChanged,
                repeat_count: 1,
                elapsed_ms: 2_000,
                ..Default::default()
            },
            RedactedHistoryEntry {
                sequence: 4,
                remote_slot: 1,
                connection_id: None,
                transition: ConnectivityTransitionKind::Interruption,
                reason: RemoteDiagnosticReason::StalePath,
                repeat_count: 1,
                elapsed_ms: 3_000,
                ..Default::default()
            },
            RedactedHistoryEntry {
                sequence: 3,
                remote_slot: 1,
                connection_id: None,
                transition: ConnectivityTransitionKind::Fallback,
                path: Some(ServingPathKind::DirectTcp),
                reason: RemoteDiagnosticReason::UdpDidNotAnswer,
                repeat_count: 1,
                elapsed_ms: 4_000,
                ..Default::default()
            },
            RedactedHistoryEntry {
                sequence: 2,
                remote_slot: 1,
                connection_id: Some("conn-out-A".to_owned()),
                transition: ConnectivityTransitionKind::Fallback,
                path: Some(ServingPathKind::DirectTcp),
                reason: RemoteDiagnosticReason::UdpDidNotAnswer,
                repeat_count: 1,
                elapsed_ms: 5_000,
                ..Default::default()
            },
            RedactedHistoryEntry {
                sequence: 1,
                remote_slot: 1,
                connection_id: Some("conn-out-B".to_owned()),
                transition: ConnectivityTransitionKind::Connected,
                path: Some(ServingPathKind::DirectQuic),
                repeat_count: 1,
                elapsed_ms: 6_000,
                ..Default::default()
            },
        ];

        // B sees ONLY its own Connected event plus genuine pairing-level AccessChanged.
        // Neither A's Fallback nor unscoped Fallback/Interruption/PathChanged bleed into B.
        let timeline_b = connection_timeline(&entries, "conn-out-B");
        assert_eq!(timeline_b.len(), 2);
        assert_eq!(timeline_b[0].sequence, 1);
        assert_eq!(timeline_b[0].title, "Connected");
        assert_eq!(timeline_b[1].sequence, 6);
        assert_eq!(timeline_b[1].title, "Access changed");
    }

    #[test]
    fn redacted_diagnostics_copy_uses_allowlist_and_excludes_identifiers_rates_credentials_and_raw_errors()
     {
        use shaman_protocol::{
            BackupPathObservation, ConnectionDirection, ConnectivityTransitionKind,
            MissingConnectionEvidence, PathInstance, PathLatencyReading, PathLossReading,
            RelayLegCarrier, TransportByteCounters,
        };

        let mut primary = PathInstance::new("path-secret-studio-1", ServingPathKind::RelayQuic);
        primary.last_response_age_ms = Some(4_000);
        primary.latency = PathLatencyReading::Measured {
            smoothed_ms: 28,
            sample_age_ms: 3_000,
        };
        primary.loss = PathLossReading::Measured {
            lost_packets: 1,
            eligible_sent_packets: 200,
        };
        primary.this_device_carrier = Some(RelayLegCarrier::Udp);
        primary.remote_carrier = Some(RelayLegCarrier::WebSocket);
        primary.traffic_counters = Some(TransportByteCounters {
            bytes_sent: 987_654,
            bytes_received: 654_321,
            sampled_at_ms: 10_000,
        });

        let mut backup =
            BackupPathObservation::ready("backup-secret-2", ServingPathKind::DirectQuic);
        backup.last_validation_age_ms = Some(6_000);
        backup.latency = PathLatencyReading::Measured {
            smoothed_ms: 14,
            sample_age_ms: 2_000,
        };

        let record = LiveConnectionRecord {
            connection_id: "conn-studio-192.168.1.40".to_owned(),
            correlation_id: None,
            direction: ConnectionDirection::Outgoing,
            peer_fingerprint: "deadbeef0123456789abcdef0123456789abcdef0123456789abcdef01234567"
                .to_owned(),
            remote_alias: Some("Studio-Secret-Name".to_owned()),
            peer_id: Some("peer-secret-99".to_owned()),
            primary: Some(primary),
            backups: vec![backup],
            backup_evidence: BackupEvidence::Complete,
            work_state: shaman_protocol::ConnectionWorkState::CarryingWork,
            subscriptions: vec![shaman_protocol::BoundSubscription {
                subscription_id: "sub-secret-token-42".to_owned(),
                session_id: Some("sess-secret-token-42".to_owned()),
                kind: shaman_protocol::SubscriptionKind::SessionEvents,
            }],
            missing_evidence: vec![MissingConnectionEvidence::RemoteRelayCarrier],
        };

        let ways = vec![
            OfferedWayCategory::Direct,
            OfferedWayCategory::Hostname,
            OfferedWayCategory::Relay,
        ];
        let attempts = vec![RemoteAttemptDetail {
            label: "Dialing direct 192.168.1.40:7443 (bearer=tok_secret_123)".to_owned(),
        }];
        let history = vec![RedactedHistoryEntry {
            sequence: 1,
            remote_slot: 1,
            connection_id: Some(record.connection_id.clone()),
            connection_slot: Some(1),
            direction: Some(ConnectionDirection::Outgoing),
            transition: ConnectivityTransitionKind::PathChanged,
            previous_path: Some(ServingPathKind::DirectQuic),
            path: Some(ServingPathKind::RelayQuic),
            reason: RemoteDiagnosticReason::StalePath,
            repeat_count: 1,
            elapsed_ms: 9_000,
            ..Default::default()
        }];

        let failed_outcome = ExplicitCheckOutcome::from_failure_message(
            "TLS handshake error to studio.internal.corp (192.168.1.40:7443) token=sk-live-secret",
        );
        assert_eq!(failed_outcome, ExplicitCheckOutcome::Failed);

        let recovery_snapshot = RemoteConnectivitySnapshot {
            udp_suppressed: true,
            diagnostic_reason: Some(RemoteDiagnosticReason::UdpDidNotAnswer),
            ..Default::default()
        };
        let recovery_note = recovery_snapshot.diagnostic_note();

        let copy = format_redacted_diagnostics(&RedactedDiagnosticsInput {
            scope: RedactedDiagnosticsScope::OutgoingConnection,
            access: RedactedAccessCategory::Paused,
            evidence_stale: false,
            connections: vec![RedactedDiagnosticsConnection {
                anonymous_ref: "conn-1".to_owned(),
                record: &record,
                ended: false,
            }],
            aggregate_backup: None,
            offered_ways: &ways,
            attempts: &attempts,
            check_standing: ExplicitCheckStanding::completed(failed_outcome, 45_000),
            recovery_note: recovery_note.as_deref(),
            discovery_standing: LocalDiscoveryStanding::DeniedOrDisabled,
            evidence_limitations: vec![
                "Local network discovery is turned off or permission-limited on this machine."
                    .to_owned(),
                "Local traffic rates are excluded from copies.".to_owned(),
            ],
            history: &history,
        });

        // Allowlist items MUST be present.
        assert!(
            copy.contains("Shaman network diagnostics (redacted)"),
            "{copy}"
        );
        assert!(copy.contains("Outgoing connection"), "{copy}");
        assert!(copy.contains("Access: Paused"), "{copy}");
        assert!(
            copy.contains("Connection conn-1 (live): Relay · QUIC"),
            "{copy}"
        );
        assert!(copy.contains("28 ms"), "{copy}");
        assert!(copy.contains("0.5%"), "{copy}");
        assert!(copy.contains("Local leg: UDP"), "{copy}");
        assert!(copy.contains("Far leg: WebSocket"), "{copy}");
        assert!(copy.contains("Backup 1: Direct · QUIC"), "{copy}");
        assert!(copy.contains("14 ms"), "{copy}");
        assert!(
            copy.contains("1 direct address · 1 hostname · 1 relay"),
            "{copy}"
        );
        assert!(copy.contains("Attempts: Direct attempt"), "{copy}");
        assert!(
            copy.contains("Stale check · Check failed · last checked 45s ago"),
            "{copy}"
        );
        assert!(copy.contains("UDP didn't answer"), "{copy}");
        assert_eq!(
            copy.matches(
                "Local network discovery is turned off or permission-limited on this machine."
            )
            .count(),
            1,
            "discovery limitation must be deduplicated:\n{copy}"
        );
        assert!(copy.contains("remote-1 · conn-1 · Path changed"), "{copy}");

        // Identifiers, rates, credentials, and raw errors MUST NOT appear.
        for forbidden in [
            "Studio-Secret-Name",
            "deadbeef",
            "192.168.1.40",
            "7443",
            "studio.internal.corp",
            "tok_secret_123",
            "sk-live-secret",
            "sess-secret-token-42",
            "peer-secret-99",
            "path-secret-studio-1",
            "backup-secret-2",
            "987654",
            "987_654",
            "654321",
            "B/s",
            "KiB/s",
            "TLS handshake",
        ] {
            assert!(
                !copy.contains(forbidden),
                "redacted copy leaked forbidden token {forbidden:?}:\n{copy}"
            );
        }
    }

    #[test]
    fn explicit_check_standing_marks_stale_after_threshold_and_never_claims_live_path() {
        let fresh = ExplicitCheckStanding::completed(ExplicitCheckOutcome::Reachable, 5_000);
        assert!(!fresh.is_stale());
        assert!(fresh.label().contains("Reachable"));
        assert!(fresh.label().contains("does not establish a live path"));

        let stale = ExplicitCheckStanding::completed(
            ExplicitCheckOutcome::Reachable,
            CHECK_STALE_THRESHOLD_MS,
        );
        assert!(stale.is_stale());
        assert!(stale.label().contains("Stale check"));
        assert!(stale.label().contains("last checked 30s ago"));
    }

    #[test]
    fn redacted_diagnostics_reports_stale_and_untracked_incoming_honestly() {
        let stale_copy = format_redacted_diagnostics(&RedactedDiagnosticsInput {
            scope: RedactedDiagnosticsScope::OutgoingPairing,
            access: RedactedAccessCategory::Allowed,
            evidence_stale: true,
            connections: Vec::new(),
            aggregate_backup: None,
            offered_ways: &[],
            attempts: &[],
            check_standing: ExplicitCheckStanding::NotRun,
            recovery_note: None,
            discovery_standing: LocalDiscoveryStanding::Active,
            evidence_limitations: Vec::new(),
            history: &[],
        });
        assert!(
            stale_copy.contains("Live paths: Unavailable (evidence stale)"),
            "{stale_copy}"
        );
        assert!(
            stale_copy.contains("Attempts: Unknown (evidence stale)"),
            "{stale_copy}"
        );
        assert!(
            stale_copy.contains("Recovery: Unknown (evidence stale)"),
            "{stale_copy}"
        );
        assert!(!stale_copy.contains("Live paths: none"), "{stale_copy}");
        assert!(!stale_copy.contains("Attempts: none"), "{stale_copy}");
        assert!(!stale_copy.contains("Recovery: none"), "{stale_copy}");

        let incoming_copy = format_redacted_diagnostics(&RedactedDiagnosticsInput {
            scope: RedactedDiagnosticsScope::IncomingPairing,
            access: RedactedAccessCategory::ReadOnly,
            evidence_stale: false,
            connections: Vec::new(),
            aggregate_backup: None,
            offered_ways: &[],
            attempts: &[],
            check_standing: ExplicitCheckStanding::NotRun,
            recovery_note: None,
            discovery_standing: LocalDiscoveryStanding::Active,
            evidence_limitations: Vec::new(),
            history: &[],
        });
        assert!(
            incoming_copy.contains("Recovery: Not tracked on incoming connections"),
            "{incoming_copy}"
        );
        assert!(!incoming_copy.contains("Recovery: none"), "{incoming_copy}");
    }
}
