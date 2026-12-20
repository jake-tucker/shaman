//! Model-owned display words and status roles for authorised remote network
//! topology discovery and source coverage (Spec #1276 Phase 3, #1249, #1250,
//! #1295).
//!
//! All user-facing copy uses ordinary English sentence case and never mentions
//! "version" or "floor" (ADR-0078).

use std::collections::BTreeSet;

use shaman_protocol::{
    ConnectionDirection, ConnectionWorkState, DisclosedBackupEvidence, DisclosedBackupPath,
    DisclosedBackupState, DisclosedConnection, DisclosedConnectionDetail, DisclosedConnectionState,
    DisclosedConnectivity, DisclosedDirection, DisclosedHistoryEvent, DisclosedLatencyReading,
    DisclosedLatencyState, DisclosedPath, DisclosedPathKind, DisclosedRelayLegCarrier,
    LiveConnectionRecord, RemoteConnectionDetailStatus, ReporterCoverage, ReporterCoverageState,
    format_elapsed_age,
};

use crate::status::StatusRole;

/// Short badge shown on a machine discovered only through another reporting
/// server.
pub const DISCOVERED_MACHINE_BADGE: &str = "Discovered";

/// Explanation shown when inspecting a machine discovered through another
/// reporting server: discovery never grants administration or session access.
pub const DISCOVERED_NO_ACCESS_NOTE: &str = "Discovered through another machine. No administration or session access is available without pairing directly.";

/// Note explaining that a current report covers only what that reporter may
/// share, without hinting at any hidden relationships.
pub const PARTIAL_COVERAGE_NOTE: &str =
    "Current reports cover only what each reporting server may share.";

/// Summary of how many distinct outgoing paired servers are currently
/// reporting, e.g. `"1 of 2 servers reporting"`.
///
/// Incoming-only peers and discovered machines are never included in
/// `coverage`.
pub fn coverage_summary_label(coverage: &[ReporterCoverage]) -> String {
    let total = coverage.len();
    if total == 0 {
        return "No paired servers".to_owned();
    }
    let reporting = coverage
        .iter()
        .filter(|entry| entry.state == ReporterCoverageState::Reporting)
        .count();
    let noun = if total == 1 { "server" } else { "servers" };
    format!("{reporting} of {total} {noun} reporting")
}

/// Plain-English status label for one paired server's reporting coverage.
/// Never mentions "version" or "floor".
pub fn coverage_state_label(state: ReporterCoverageState, reporter_name: &str) -> String {
    match state {
        ReporterCoverageState::Reporting => "Reporting".to_owned(),
        ReporterCoverageState::NoExistingConnection => {
            "Not connected · no existing connection".to_owned()
        }
        ReporterCoverageState::AccessRestricted => {
            "Access restricted · network read not allowed".to_owned()
        }
        ReporterCoverageState::ReporterNeedsUpdate => {
            format!("Shaman on {reporter_name} needs updating")
        }
        ReporterCoverageState::LocalNeedsUpdate => {
            "Shaman on this machine needs updating".to_owned()
        }
        ReporterCoverageState::Unavailable => "Unavailable".to_owned(),
        ReporterCoverageState::Stale => "Stale · waiting for fresh report".to_owned(),
        ReporterCoverageState::Delayed => "Delayed · waiting for report".to_owned(),
    }
}

/// Plain-English status label for one paired server's reporting coverage entry,
/// surfacing capacity delays when an active reporter is being paced (`#1296`).
pub fn coverage_entry_label(entry: &ReporterCoverage) -> String {
    let base = coverage_state_label(entry.state, &entry.reporter_name);
    if entry.state == ReporterCoverageState::Reporting && entry.delayed {
        format!("{base} · updates delayed")
    } else {
        base
    }
}

/// Semantic status role for one paired server's reporting coverage.
pub const fn coverage_status_role(state: ReporterCoverageState) -> StatusRole {
    match state {
        ReporterCoverageState::Reporting => StatusRole::Success,
        ReporterCoverageState::NoExistingConnection | ReporterCoverageState::Delayed => {
            StatusRole::Info
        }
        ReporterCoverageState::AccessRestricted
        | ReporterCoverageState::ReporterNeedsUpdate
        | ReporterCoverageState::LocalNeedsUpdate
        | ReporterCoverageState::Unavailable
        | ReporterCoverageState::Stale => StatusRole::Warning,
    }
}

/// Explanation shown when a reporter's retained observation is stale after
/// confirmed loss, broken continuity, or 30 s silence (`#1250`, `#1296`).
pub const REMOTE_STALE_NOTE: &str = "Report is stale and live connection claims have been withdrawn. Losing a reporter does not prove remote machines disconnected.";

/// Explanation shown when an unrecoverable coverage gap occurred in remotely
/// obtained recent changes (`#1252`, `#1299`).
pub const REMOTE_HISTORY_GAP_NOTE: &str = "Coverage gap — earlier remote changes may be missing. Missing coverage does not mean remote machines disconnected.";

/// Empty state wording for a reported relationship or connection with no
/// permitted recent changes in the 15-minute window (`#1299`).
pub const REMOTE_EMPTY_HISTORY_NOTE: &str =
    "No permitted recent changes recorded in the last 15 minutes.";

/// Privacy boundary explanation shown in remote connection details (`#1299`).
pub const REMOTE_LATENCY_LOCAL_ONLY_NOTE: &str =
    "Traffic rates, packet loss, and session activity stay local to each machine.";

/// Formats a reporter's disclosed latency reading in ordinary sentence case,
/// mapping omitted readings from older peers to `"Unavailable"` (`#1252`,
/// `#1299`).
pub fn disclosed_latency_label(latency: Option<&DisclosedLatencyReading>) -> String {
    match latency {
        Some(reading) => reading.label(),
        None => "Unavailable".to_owned(),
    }
}

/// Formats a user-initiated redacted diagnostic summary for a reported
/// relationship or reported connection using the strict `#1252` / `#1299`
/// allowlist.
///
/// Includes only available latency, measurement ages, transport kinds,
/// anonymous connection references, relative timing, and permitted reason
/// categories — never names, fingerprints, addresses, interfaces, sessions,
/// credentials, packet loss, or traffic rates.
pub fn format_remote_redacted_diagnostics(
    is_single_connection: bool,
    stale: bool,
    history_gap: bool,
    connections: &[&DisclosedConnection],
    history: &[DisclosedHistoryEvent],
) -> String {
    let mut lines = vec![
        "Shaman network diagnostics (redacted)".to_owned(),
        format!(
            "Scope: {}",
            if is_single_connection {
                "reported connection"
            } else {
                "reported relationship"
            }
        ),
        format!("Standing: {}", if stale { "stale" } else { "reporting" }),
    ];

    let mut conn_slots: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    for (idx, conn) in connections.iter().enumerate() {
        let anon = format!("conn-{}", idx + 1);
        conn_slots.insert(conn.connection_id.as_str(), anon.clone());
        let primary_latency =
            disclosed_latency_label(conn.primary.as_ref().and_then(|p| p.latency.as_ref()));
        lines.push(format!(
            "{anon} · {} · {} · latency {primary_latency} · {}",
            conn.state.label(),
            conn.primary_label(),
            conn.backup_summary_label(),
        ));
        for backup in &conn.backups {
            let b_lat = disclosed_latency_label(backup.latency.as_ref());
            lines.push(format!(
                "  backup · {} · {} · latency {b_lat}",
                backup.state.label(),
                backup.label(),
            ));
        }
    }

    if history_gap {
        lines.push("Coverage gap: earlier remote changes may be missing.".to_owned());
    }

    if history.is_empty() {
        lines.push(format!("Recent changes: {REMOTE_EMPTY_HISTORY_NOTE}"));
    } else {
        lines.push("Recent changes:".to_owned());
        let mut next_extra = connections.len() + 1;
        for ev in history {
            let anon_ref = ev.connection_id.as_deref().map(|id| {
                if let Some(existing) = conn_slots.get(id) {
                    existing.clone()
                } else {
                    let slot = format!("conn-{next_extra}");
                    next_extra += 1;
                    conn_slots.insert(id, slot.clone());
                    slot
                }
            });
            lines.push(format!(
                "  {}",
                ev.format_redacted_line(anon_ref.as_deref())
            ));
        }
    }

    lines.push(
        "Excluded: traffic rates, packet loss, session activity, addresses, and machine names."
            .to_owned(),
    );
    lines.join("\n")
}

/// Concise edge label for a stale disclosed remote relationship in the graph.
pub fn disclosed_stale_edge_label(reporter_name: &str) -> String {
    format!("→ Stale · via {reporter_name}")
}

/// Coarse connectivity label for a disclosed remote relationship.
pub const fn disclosed_connectivity_label(connectivity: DisclosedConnectivity) -> &'static str {
    match connectivity {
        DisclosedConnectivity::Connected => "Connected",
        DisclosedConnectivity::Idle => "Idle",
        DisclosedConnectivity::Unavailable => "Unavailable",
        DisclosedConnectivity::Unknown => "Status unknown",
    }
}

/// Semantic status role for a disclosed remote relationship's connectivity.
pub const fn disclosed_connectivity_role(connectivity: DisclosedConnectivity) -> StatusRole {
    match connectivity {
        DisclosedConnectivity::Connected => StatusRole::Success,
        DisclosedConnectivity::Idle | DisclosedConnectivity::Unknown => StatusRole::Info,
        DisclosedConnectivity::Unavailable => StatusRole::Warning,
    }
}

/// Formats a disclosed directed relationship with its direction arrow.
pub fn disclosed_direction_label(
    direction: DisclosedDirection,
    reporter_name: &str,
    peer_name: &str,
) -> String {
    match direction {
        DisclosedDirection::Outgoing => format!("{reporter_name} → {peer_name}"),
        DisclosedDirection::Incoming => format!("{peer_name} → {reporter_name}"),
        DisclosedDirection::Unknown => format!("{reporter_name} ↔ {peer_name}"),
    }
}

/// Short attribution line naming which reporting server observed a
/// relationship or discovered machine.
pub fn reported_by_label(reporter_name: &str) -> String {
    format!("Reported by {reporter_name}")
}

/// Concise edge label for a disclosed remote relationship in the graph.
pub fn disclosed_edge_label(connectivity: DisclosedConnectivity, reporter_name: &str) -> String {
    format!(
        "→ {} · via {reporter_name}",
        disclosed_connectivity_label(connectivity)
    )
}

// ---------------------------------------------------------------------------
// Multi-machine observation reconciliation (`#1250`, `#1297`)
// ---------------------------------------------------------------------------

/// Heading/badge shown when two endpoints positively matched on the same
/// connection report conflicting state, primary path, or backup readiness.
pub const REPORTS_DIFFER_LABEL: &str = "Reports differ";

/// Summary shown when both endpoints positively matched on the same connection
/// and report compatible observations.
pub const REPORTS_AGREE_LABEL: &str = "Confirmed by both endpoints";

/// Short label used when both endpoints report on a directed pairing without a
/// positive correlation match so no exact combined count is claimed.
pub const UNMATCHED_ACCOUNTS_SHORT_LABEL: &str = "Separate reports · unmatched";

/// Detailed explanation shown when overlapping endpoint reports lack a positive
/// correlation match.
pub const UNMATCHED_ACCOUNTS_NOTE: &str = "Separate endpoint reports without a shared connection match; combined count cannot be confirmed.";

/// Note shown when this machine's own observation takes precedence over a
/// differing report from the other endpoint of the same connection.
pub const LOCAL_PRECEDENCE_NOTE: &str =
    "Showing this machine's observation; the other endpoint reported a different state.";

/// Formats an observation age in milliseconds using Shaman's compact elapsed
/// age format (`"just now"`, `"2s ago"`, `"1m 5s ago"`, or `"age unknown"`).
pub fn format_observation_age(age_ms: Option<u64>) -> String {
    match age_ms {
        None => "age unknown".to_owned(),
        Some(ms) => format_elapsed_age(ms),
    }
}

/// Concise summary shown when two positively matched endpoints disagree,
/// naming both sources and their observation ages (`#1250`, `#1297`).
pub fn reports_differ_summary(
    primary: &AttributedConnectionAccount,
    secondary: &AttributedConnectionAccount,
) -> String {
    format!(
        "{REPORTS_DIFFER_LABEL} · {} ({}) vs {} ({})",
        primary.source_name,
        primary.age_label(),
        secondary.source_name,
        secondary.age_label(),
    )
}

/// Which endpoint of a directed pairing (`source -> target`) produced an
/// [`AttributedConnectionAccount`].
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum EndpointAccountRole {
    /// The outgoing initiator (`source_fingerprint`).
    Source,
    /// The incoming server (`target_fingerprint`).
    Target,
}

/// One endpoint's attributed observation of a single live connection on a
/// directed pairing (`#1250`, `#1297`).
///
/// Always retains its own `(state, primary, backups, backup_evidence)` intact;
/// reconciliation never splices one endpoint's primary onto another endpoint's
/// backup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttributedConnectionAccount {
    pub source_fingerprint: String,
    pub source_name: String,
    pub is_local: bool,
    pub endpoint_role: EndpointAccountRole,
    pub connection_id: String,
    pub correlation_id: Option<String>,
    pub state: DisclosedConnectionState,
    pub primary: Option<DisclosedPath>,
    pub backups: Vec<DisclosedBackupPath>,
    pub backup_evidence: DisclosedBackupEvidence,
    pub observation_age_ms: Option<u64>,
}

impl AttributedConnectionAccount {
    /// Builds a local attributed account from this machine's own
    /// [`LiveConnectionRecord`].
    ///
    /// Uses the age of this machine's own observation (`observation_age_ms`,
    /// e.g. `Some(0)` for a current local snapshot) rather than
    /// `primary.last_response_age_ms`, so an idle live connection does not
    /// appear stale beside a recently received remote report (`#1297`).
    pub fn from_local(
        record: &LiveConnectionRecord,
        local_fingerprint: &str,
        local_name: &str,
        observation_age_ms: Option<u64>,
    ) -> Self {
        let endpoint_role = match record.direction {
            ConnectionDirection::Outgoing => EndpointAccountRole::Source,
            ConnectionDirection::Incoming => EndpointAccountRole::Target,
        };
        let state = match record.work_state {
            ConnectionWorkState::Draining => DisclosedConnectionState::Draining,
            ConnectionWorkState::CarryingWork | ConnectionWorkState::Idle => {
                DisclosedConnectionState::Active
            }
            ConnectionWorkState::Unknown => DisclosedConnectionState::Unknown,
        };
        let primary = record.primary.as_ref().map(|p| DisclosedPath {
            path_id: p.path_id.clone(),
            kind: DisclosedPathKind::from(p.kind),
            reporter_leg_carrier: p.this_device_carrier.map(DisclosedRelayLegCarrier::from),
            peer_leg_carrier: p.remote_carrier.map(DisclosedRelayLegCarrier::from),
            latency: None,
        });
        let backups = record
            .backups
            .iter()
            .map(|b| DisclosedBackupPath {
                path_id: b.path_id.clone(),
                kind: DisclosedPathKind::from(b.kind),
                reporter_leg_carrier: b.this_device_carrier.map(DisclosedRelayLegCarrier::from),
                peer_leg_carrier: b.remote_carrier.map(DisclosedRelayLegCarrier::from),
                state: DisclosedBackupState::from(b.state),
                latency: None,
            })
            .collect();
        Self {
            source_fingerprint: local_fingerprint.to_owned(),
            source_name: local_name.to_owned(),
            is_local: true,
            endpoint_role,
            connection_id: record.connection_id.clone(),
            correlation_id: record.correlation_id.clone(),
            state,
            primary,
            backups,
            backup_evidence: DisclosedBackupEvidence::from(record.backup_evidence),
            observation_age_ms,
        }
    }

    /// Builds a remote attributed account from a reporting server's
    /// [`DisclosedConnection`].
    ///
    /// Returns `None` when `direction` is [`DisclosedDirection::Unknown`] so an
    /// unknown direction is never filed under outgoing or incoming matching
    /// (`#1297`).
    pub fn from_disclosed(
        conn: &DisclosedConnection,
        reporter_fingerprint: &str,
        reporter_name: &str,
        direction: DisclosedDirection,
        observation_age_ms: Option<u64>,
    ) -> Option<Self> {
        let endpoint_role = match direction {
            DisclosedDirection::Outgoing => EndpointAccountRole::Source,
            DisclosedDirection::Incoming => EndpointAccountRole::Target,
            DisclosedDirection::Unknown => return None,
        };
        Some(Self {
            source_fingerprint: reporter_fingerprint.to_owned(),
            source_name: reporter_name.to_owned(),
            is_local: false,
            endpoint_role,
            connection_id: conn.connection_id.clone(),
            correlation_id: conn.correlation_id.clone(),
            state: conn.state,
            primary: conn.primary.clone(),
            backups: conn.backups.clone(),
            backup_evidence: conn.backup_evidence,
            observation_age_ms,
        })
    }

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

    pub fn age_label(&self) -> String {
        format_observation_age(self.observation_age_ms)
    }

    /// Source name and observation age, e.g. `"Studio · 2 s ago"`.
    pub fn attribution_label(&self) -> String {
        format!("{} · {}", self.source_name, self.age_label())
    }

    /// Complete single-endpoint path and backup summary without splicing any
    /// field from another endpoint.
    pub fn observation_summary(&self) -> String {
        if self.state == DisclosedConnectionState::Draining {
            format!(
                "Draining · {} · {}",
                self.primary_label(),
                self.backup_summary_label()
            )
        } else {
            format!("{} · {}", self.primary_label(), self.backup_summary_label())
        }
    }
}

/// Whether two positively matched endpoint accounts agree or disagree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReconciliationAgreement {
    Agreed,
    ReportsDiffer,
}

/// Compares two positively matched endpoint accounts for the same connection.
///
/// A missing or unknown field supplies no contrary evidence (`#1250`).
pub fn accounts_agree(
    a: &AttributedConnectionAccount,
    b: &AttributedConnectionAccount,
) -> ReconciliationAgreement {
    if a.state != DisclosedConnectionState::Unknown
        && b.state != DisclosedConnectionState::Unknown
        && a.state != b.state
    {
        return ReconciliationAgreement::ReportsDiffer;
    }

    let a_primary_kind = a
        .primary
        .as_ref()
        .map(|p| p.kind)
        .filter(|k| *k != DisclosedPathKind::Unknown);
    let b_primary_kind = b
        .primary
        .as_ref()
        .map(|p| p.kind)
        .filter(|k| *k != DisclosedPathKind::Unknown);
    if let (Some(ak), Some(bk)) = (a_primary_kind, b_primary_kind)
        && ak != bk
    {
        return ReconciliationAgreement::ReportsDiffer;
    }

    let a_ready: BTreeSet<DisclosedPathKind> = a
        .ready_backups()
        .map(|b| b.kind)
        .filter(|k| *k != DisclosedPathKind::Unknown)
        .collect();
    let b_ready: BTreeSet<DisclosedPathKind> = b
        .ready_backups()
        .map(|b| b.kind)
        .filter(|k| *k != DisclosedPathKind::Unknown)
        .collect();

    if (!a_ready.is_empty()
        && b_ready.is_empty()
        && b.backup_evidence == DisclosedBackupEvidence::Complete)
        || (!b_ready.is_empty()
            && a_ready.is_empty()
            && a.backup_evidence == DisclosedBackupEvidence::Complete)
    {
        return ReconciliationAgreement::ReportsDiffer;
    }
    if a.backup_evidence == DisclosedBackupEvidence::Complete
        && b.backup_evidence == DisclosedBackupEvidence::Complete
        && a_ready != b_ready
    {
        return ReconciliationAgreement::ReportsDiffer;
    }

    ReconciliationAgreement::Agreed
}

/// One reconciled connection entry on a directed pairing (`#1250`, `#1297`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReconciledConnection {
    /// Positively matched across both endpoints of the same directed pairing
    /// via their shared opaque `correlation_id`. Counted once while keeping
    /// both endpoints' complete attributed accounts.
    Matched {
        correlation_id: String,
        /// Local account when this machine is one of the endpoints; otherwise
        /// the outgoing (`Source`) endpoint's account. Never chosen by wall
        /// clock.
        primary_account: AttributedConnectionAccount,
        /// The other endpoint's complete attributed account.
        secondary_account: Box<AttributedConnectionAccount>,
        agreement: ReconciliationAgreement,
    },
    /// Unmatched single-endpoint account retained separately without inventing
    /// a match by time, address, name, or path kind.
    Unmatched(AttributedConnectionAccount),
}

impl ReconciledConnection {
    pub const fn is_matched(&self) -> bool {
        matches!(self, Self::Matched { .. })
    }

    pub const fn reports_differ(&self) -> bool {
        matches!(
            self,
            Self::Matched {
                agreement: ReconciliationAgreement::ReportsDiffer,
                ..
            }
        )
    }

    pub fn correlation_id(&self) -> Option<&str> {
        match self {
            Self::Matched { correlation_id, .. } => Some(correlation_id.as_str()),
            Self::Unmatched(account) => account.correlation_id.as_deref(),
        }
    }

    pub fn primary_account(&self) -> &AttributedConnectionAccount {
        match self {
            Self::Matched {
                primary_account, ..
            } => primary_account,
            Self::Unmatched(account) => account,
        }
    }

    pub fn secondary_account(&self) -> Option<&AttributedConnectionAccount> {
        match self {
            Self::Matched {
                secondary_account, ..
            } => Some(secondary_account.as_ref()),
            Self::Unmatched(_) => None,
        }
    }

    pub fn accounts(&self) -> Vec<&AttributedConnectionAccount> {
        match self {
            Self::Matched {
                primary_account,
                secondary_account,
                ..
            } => vec![primary_account, secondary_account.as_ref()],
            Self::Unmatched(account) => vec![account],
        }
    }
}

/// Reconciled view of all live connection observations for one directed pairing
/// (`source_fingerprint -> target_fingerprint`, `#1250`, `#1297`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReconciledDirectedPairing {
    pub source_fingerprint: String,
    pub target_fingerprint: String,
    pub connections: Vec<ReconciledConnection>,
    /// `Some(n)` when all connections are from one endpoint or every
    /// overlapping endpoint account positively matched; `None` when both
    /// endpoints have unmatched accounts so no exact combined count may be
    /// claimed.
    pub exact_connection_count: Option<usize>,
    pub has_disagreement: bool,
    pub has_local_evidence: bool,
}

impl ReconciledDirectedPairing {
    pub fn count_label(&self) -> String {
        match self.exact_connection_count {
            Some(0) => "No live connections".to_owned(),
            Some(1) => "1 connection".to_owned(),
            Some(n) => format!("{n} connections"),
            None => UNMATCHED_ACCOUNTS_SHORT_LABEL.to_owned(),
        }
    }
}

/// Reconciles live connection accounts reported by the outgoing (`Source`) and
/// incoming (`Target`) endpoints of one directed pairing
/// (`source_fingerprint -> target_fingerprint`).
///
/// Invariants (`#1250`, `#1297`):
/// - Requires a positive exact `correlation_id` match between a `Source`
///   account and a `Target` account within this directed pairing. Never matches
///   by time, age, address, name, or path kind.
/// - Counts each matched connection once while preserving both complete
///   attributed accounts.
/// - Gives local evidence (`is_local == true`) precedence on this machine's
///   connections while still exposing disagreement.
/// - Never chooses by wall clock and never splices one endpoint's primary onto
///   the other endpoint's backup.
/// - When both endpoints have unmatched accounts, retains them separately with
///   `exact_connection_count: None`.
pub fn reconcile_directed_pairing(
    source_fingerprint: String,
    target_fingerprint: String,
    source_accounts: Vec<AttributedConnectionAccount>,
    target_accounts: Vec<AttributedConnectionAccount>,
) -> ReconciledDirectedPairing {
    let mut used_targets = vec![false; target_accounts.len()];
    let mut connections = Vec::new();
    let mut unmatched_source_count = 0usize;

    for src in source_accounts {
        let matched_target_idx = src
            .correlation_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .and_then(|src_corr| {
                target_accounts
                    .iter()
                    .enumerate()
                    .find(|(idx, dst)| {
                        !used_targets[*idx] && dst.correlation_id.as_deref() == Some(src_corr)
                    })
                    .map(|(idx, _)| idx)
            });

        if let Some(t_idx) = matched_target_idx {
            used_targets[t_idx] = true;
            let dst = target_accounts[t_idx].clone();
            let correlation_id = src.correlation_id.clone().unwrap_or_default();
            let agreement = accounts_agree(&src, &dst);
            let (primary_account, secondary_account) = if dst.is_local && !src.is_local {
                (dst, src)
            } else {
                (src, dst)
            };
            connections.push(ReconciledConnection::Matched {
                correlation_id,
                primary_account,
                secondary_account: Box::new(secondary_account),
                agreement,
            });
        } else {
            unmatched_source_count += 1;
            connections.push(ReconciledConnection::Unmatched(src));
        }
    }

    let mut unmatched_target_count = 0usize;
    for (idx, dst) in target_accounts.into_iter().enumerate() {
        if !used_targets[idx] {
            unmatched_target_count += 1;
            connections.push(ReconciledConnection::Unmatched(dst));
        }
    }

    let exact_connection_count = if unmatched_source_count > 0 && unmatched_target_count > 0 {
        None
    } else {
        Some(connections.len())
    };
    let has_disagreement = connections.iter().any(ReconciledConnection::reports_differ);
    let has_local_evidence = connections
        .iter()
        .any(|c| c.accounts().iter().any(|a| a.is_local));

    ReconciledDirectedPairing {
        source_fingerprint,
        target_fingerprint,
        connections,
        exact_connection_count,
        has_disagreement,
        has_local_evidence,
    }
}

/// Plain-English status note when an on-demand remote connection detail reveal
/// does not return details (`#1298`). Never mentions "version" or "floor".
pub fn remote_detail_status_note(
    status: RemoteConnectionDetailStatus,
    reporter_name: &str,
) -> String {
    match status {
        RemoteConnectionDetailStatus::Loaded => String::new(),
        RemoteConnectionDetailStatus::ReferenceExpired => {
            "Connection details are no longer available for this reference.".to_owned()
        }
        RemoteConnectionDetailStatus::AccessRestricted => {
            format!("Access restricted — network read is not allowed on {reporter_name}.")
        }
        RemoteConnectionDetailStatus::ReporterNeedsUpdate => {
            format!("Shaman on {reporter_name} needs updating to reveal connection details.")
        }
        RemoteConnectionDetailStatus::LocalNeedsUpdate => {
            "Shaman on this machine needs updating to reveal connection details.".to_owned()
        }
        RemoteConnectionDetailStatus::NoExistingConnection => {
            format!("No existing connection to {reporter_name}.")
        }
        RemoteConnectionDetailStatus::Unavailable => {
            "Connection details are currently unavailable.".to_owned()
        }
    }
}

/// Plain-English latency label for a revealed remote path (`#1298`).
pub fn disclosed_detail_latency_label(state: DisclosedLatencyState, ms: Option<u64>) -> String {
    match (state, ms) {
        (DisclosedLatencyState::Measured, Some(ms)) => format!("{ms} ms"),
        (DisclosedLatencyState::AwaitingMeasurement, _) => "Awaiting measurement".to_owned(),
        _ => "Unavailable".to_owned(),
    }
}

/// Formats a strictly redacted diagnostic summary for one reported remote
/// connection (`#1298`), safe for clipboard copy even after identifying
/// network details have been revealed.
///
/// Strict allowlist: direction category, connection state, report standing and
/// relative age, transport kinds, relay leg carriers, backup states/evidence,
/// and (when revealed) measured latency and relative ages. Never includes
/// addresses, hostnames, relay URLs, interfaces, Wi-Fi names, machine names,
/// fingerprints, opaque references, credentials, grants, sessions, or raw
/// errors.
pub fn format_redacted_remote_connection_diagnostics(
    direction: DisclosedDirection,
    connection: &DisclosedConnection,
    stale: bool,
    delayed: bool,
    last_progress_age_ms: Option<u64>,
    revealed: Option<&DisclosedConnectionDetail>,
) -> String {
    let mut lines = Vec::new();
    lines.push("Shaman network diagnostics (redacted)".to_owned());
    lines.push("Scope: Reported remote connection".to_owned());
    let dir_label = match direction {
        DisclosedDirection::Outgoing => "Outgoing (from reporter)",
        DisclosedDirection::Incoming => "Incoming (to reporter)",
        DisclosedDirection::Unknown => "Unknown",
    };
    lines.push(format!("Direction: {dir_label}"));
    lines.push(format!("Connection state: {}", connection.state.label()));
    let standing = if stale {
        "Stale"
    } else if delayed {
        "Current (updates delayed)"
    } else {
        "Current"
    };
    if let Some(age_ms) = last_progress_age_ms {
        lines.push(format!(
            "Report standing: {standing} (last progress {} ago)",
            format_relative_age_ms(age_ms)
        ));
    } else {
        lines.push(format!("Report standing: {standing}"));
    }

    lines.push(format!("Primary path: {}", connection.primary_label()));
    if let Some(detail) = revealed
        && let Some(primary) = &detail.primary
        && connection
            .primary
            .as_ref()
            .is_some_and(|p| p.path_id == primary.path_id)
    {
        lines.push(format!(
            "Primary latency: {}",
            disclosed_detail_latency_label(primary.latency_state, primary.latency_ms)
        ));
        if let Some(age_ms) = primary.last_response_age_ms {
            lines.push(format!(
                "Primary last response: {} ago",
                format_relative_age_ms(age_ms)
            ));
        }
    }

    lines.push(format!("Backups: {}", connection.backup_summary_label()));
    let evidence_label = match connection.backup_evidence {
        DisclosedBackupEvidence::Complete => "Complete",
        DisclosedBackupEvidence::Incomplete => "Incomplete",
    };
    lines.push(format!("Backup evidence: {evidence_label}"));
    if !connection.backups.is_empty() {
        for (idx, backup) in connection.backups.iter().enumerate() {
            let mut line = format!(
                "- Backup {}: {} · {}",
                idx + 1,
                backup.state.label(),
                backup.label()
            );
            if let Some(detail) = revealed
                && let Some(bd) = detail
                    .backups
                    .iter()
                    .find(|bd| bd.path_id == backup.path_id)
            {
                let lat = disclosed_detail_latency_label(bd.latency_state, bd.latency_ms);
                line.push_str(&format!(" · latency {lat}"));
                if let Some(age_ms) = bd.last_validation_age_ms {
                    line.push_str(&format!(
                        " · validated {} ago",
                        format_relative_age_ms(age_ms)
                    ));
                }
            }
            lines.push(line);
        }
    }

    lines.push(
        "Redaction: Addresses, hostnames, relay URLs, interfaces, machine names, and fingerprints are omitted."
            .to_owned(),
    );
    lines.join("\n")
}

fn format_relative_age_ms(age_ms: u64) -> String {
    if age_ms < 1_000 {
        format!("{age_ms} ms")
    } else if age_ms < 60_000 {
        format!("{} s", age_ms / 1_000)
    } else {
        format!("{} min", age_ms / 60_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_summary_counts_distinct_reporting_servers() {
        assert_eq!(coverage_summary_label(&[]), "No paired servers");

        let one = vec![ReporterCoverage {
            reporter_fingerprint: "aa".repeat(32),
            reporter_name: "Studio".to_owned(),
            state: ReporterCoverageState::Reporting,
            disclosed_relationship_count: 1,
            stale: false,
            delayed: false,
            last_progress_age_ms: Some(0),
            expires_in_ms: None,
        }];
        assert_eq!(coverage_summary_label(&one), "1 of 1 server reporting");

        let three = vec![
            ReporterCoverage {
                reporter_fingerprint: "aa".repeat(32),
                reporter_name: "Studio".to_owned(),
                state: ReporterCoverageState::Reporting,
                disclosed_relationship_count: 2,
                stale: false,
                delayed: true,
                last_progress_age_ms: Some(150),
                expires_in_ms: None,
            },
            ReporterCoverage {
                reporter_fingerprint: "bb".repeat(32),
                reporter_name: "Mini".to_owned(),
                state: ReporterCoverageState::NoExistingConnection,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            },
            ReporterCoverage {
                reporter_fingerprint: "cc".repeat(32),
                reporter_name: "Lab".to_owned(),
                state: ReporterCoverageState::AccessRestricted,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            },
        ];
        assert_eq!(coverage_summary_label(&three), "1 of 3 servers reporting");
        assert_eq!(
            coverage_entry_label(&three[0]),
            "Reporting · updates delayed"
        );
    }

    #[test]
    fn coverage_state_labels_never_mention_version_or_floor() {
        for state in [
            ReporterCoverageState::Reporting,
            ReporterCoverageState::NoExistingConnection,
            ReporterCoverageState::AccessRestricted,
            ReporterCoverageState::ReporterNeedsUpdate,
            ReporterCoverageState::LocalNeedsUpdate,
            ReporterCoverageState::Unavailable,
            ReporterCoverageState::Stale,
            ReporterCoverageState::Delayed,
        ] {
            let label = coverage_state_label(state, "Studio");
            let lower = label.to_ascii_lowercase();
            assert!(!lower.contains("version"), "label leaked version: {label}");
            assert!(!lower.contains("floor"), "label leaked floor: {label}");
        }
        for copy in [
            REPORTS_DIFFER_LABEL,
            REPORTS_AGREE_LABEL,
            UNMATCHED_ACCOUNTS_SHORT_LABEL,
            UNMATCHED_ACCOUNTS_NOTE,
            LOCAL_PRECEDENCE_NOTE,
        ] {
            let lower = copy.to_ascii_lowercase();
            assert!(!lower.contains("version"), "copy leaked version: {copy}");
            assert!(!lower.contains("floor"), "copy leaked floor: {copy}");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_account(
        fp: &str,
        name: &str,
        is_local: bool,
        role: EndpointAccountRole,
        conn_id: &str,
        corr_id: Option<&str>,
        primary_kind: Option<DisclosedPathKind>,
        ready_backup: Option<DisclosedPathKind>,
        backup_evidence: DisclosedBackupEvidence,
        age_ms: Option<u64>,
    ) -> AttributedConnectionAccount {
        AttributedConnectionAccount {
            source_fingerprint: fp.to_owned(),
            source_name: name.to_owned(),
            is_local,
            endpoint_role: role,
            connection_id: conn_id.to_owned(),
            correlation_id: corr_id.map(str::to_owned),
            state: DisclosedConnectionState::Active,
            primary: primary_kind.map(|kind| DisclosedPath {
                path_id: format!("p-{conn_id}"),
                kind,
                reporter_leg_carrier: None,
                peer_leg_carrier: None,
                latency: None,
            }),
            backups: ready_backup
                .map(|kind| {
                    vec![DisclosedBackupPath {
                        path_id: format!("b-{conn_id}"),
                        kind,
                        reporter_leg_carrier: None,
                        peer_leg_carrier: None,
                        state: DisclosedBackupState::Ready,
                        latency: None,
                    }]
                })
                .unwrap_or_default(),
            backup_evidence,
            observation_age_ms: age_ms,
        }
    }

    #[test]
    fn reconciliation_matches_only_on_positive_correlation_id_and_counts_once() {
        let studio = sample_account(
            "studio",
            "Studio",
            false,
            EndpointAccountRole::Source,
            "c1",
            Some("corr-aaa"),
            Some(DisclosedPathKind::DirectQuic),
            Some(DisclosedPathKind::RelayQuic),
            DisclosedBackupEvidence::Complete,
            Some(2_000),
        );
        let nas = sample_account(
            "nas",
            "NAS",
            false,
            EndpointAccountRole::Target,
            "c9",
            Some("corr-aaa"),
            Some(DisclosedPathKind::RelayQuic),
            None,
            DisclosedBackupEvidence::Complete,
            Some(5_000),
        );

        let reconciled = reconcile_directed_pairing(
            "studio".to_owned(),
            "nas".to_owned(),
            vec![studio],
            vec![nas],
        );
        assert_eq!(reconciled.exact_connection_count, Some(1));
        assert_eq!(reconciled.count_label(), "1 connection");
        assert!(reconciled.has_disagreement);
        assert_eq!(reconciled.connections.len(), 1);

        match &reconciled.connections[0] {
            ReconciledConnection::Matched {
                correlation_id,
                primary_account,
                secondary_account,
                agreement,
            } => {
                assert_eq!(correlation_id, "corr-aaa");
                assert_eq!(*agreement, ReconciliationAgreement::ReportsDiffer);
                // Neither endpoint's primary is spliced onto the other's backup.
                assert_eq!(primary_account.source_name, "Studio");
                assert_eq!(primary_account.primary_label(), "Direct · QUIC");
                assert_eq!(
                    primary_account.backup_summary_label(),
                    "Backup ready · Relay · QUIC"
                );
                assert_eq!(primary_account.age_label(), "2s ago");

                assert_eq!(secondary_account.source_name, "NAS");
                assert_eq!(secondary_account.primary_label(), "Relay · QUIC");
                assert_eq!(secondary_account.backup_summary_label(), "No backup");
                assert_eq!(secondary_account.age_label(), "5s ago");
                assert_eq!(
                    reports_differ_summary(primary_account, secondary_account),
                    "Reports differ · Studio (2s ago) vs NAS (5s ago)"
                );
            }
            ReconciledConnection::Unmatched(_) => panic!("expected positive match"),
        }
    }

    #[test]
    fn reconciliation_without_positive_match_keeps_separate_accounts_without_exact_count() {
        // Same path kind, same age, same directed pairing — but missing correlation_id!
        let studio = sample_account(
            "studio",
            "Studio",
            false,
            EndpointAccountRole::Source,
            "c1",
            None,
            Some(DisclosedPathKind::DirectQuic),
            None,
            DisclosedBackupEvidence::Complete,
            Some(1_000),
        );
        let nas = sample_account(
            "nas",
            "NAS",
            false,
            EndpointAccountRole::Target,
            "c1",
            Some("corr-only-on-nas"),
            Some(DisclosedPathKind::DirectQuic),
            None,
            DisclosedBackupEvidence::Complete,
            Some(1_000),
        );

        let reconciled = reconcile_directed_pairing(
            "studio".to_owned(),
            "nas".to_owned(),
            vec![studio],
            vec![nas],
        );
        assert_eq!(reconciled.exact_connection_count, None);
        assert_eq!(reconciled.count_label(), UNMATCHED_ACCOUNTS_SHORT_LABEL);
        assert!(!reconciled.has_disagreement);
        assert_eq!(reconciled.connections.len(), 2);
        assert!(reconciled.connections.iter().all(|c| !c.is_matched()));
    }

    #[test]
    fn reconciliation_prefers_local_evidence_and_exposes_disagreement() {
        // Incoming pairing: Studio -> This machine (so Target is local!).
        let studio_remote = sample_account(
            "studio",
            "Studio",
            false,
            EndpointAccountRole::Source,
            "c4",
            Some("corr-local"),
            Some(DisclosedPathKind::RelayQuic),
            None,
            DisclosedBackupEvidence::Complete,
            Some(500), // Newer wall-clock age on remote MUST NOT override local precedence!
        );
        let this_machine_local = sample_account(
            "local",
            "This machine",
            true,
            EndpointAccountRole::Target,
            "conn-in-3",
            Some("corr-local"),
            Some(DisclosedPathKind::DirectQuic),
            Some(DisclosedPathKind::RelayQuic),
            DisclosedBackupEvidence::Complete,
            Some(8_000),
        );

        let reconciled = reconcile_directed_pairing(
            "studio".to_owned(),
            "local".to_owned(),
            vec![studio_remote],
            vec![this_machine_local],
        );
        assert_eq!(reconciled.exact_connection_count, Some(1));
        assert!(reconciled.has_disagreement);
        assert!(reconciled.has_local_evidence);
        match &reconciled.connections[0] {
            ReconciledConnection::Matched {
                primary_account,
                secondary_account,
                agreement,
                ..
            } => {
                assert_eq!(*agreement, ReconciliationAgreement::ReportsDiffer);
                assert!(primary_account.is_local);
                assert_eq!(primary_account.source_name, "This machine");
                assert_eq!(primary_account.primary_label(), "Direct · QUIC");
                assert_eq!(secondary_account.source_name, "Studio");
                assert_eq!(secondary_account.primary_label(), "Relay · QUIC");
            }
            ReconciledConnection::Unmatched(_) => panic!("expected local+remote match"),
        }
    }

    #[test]
    fn missing_fields_supply_no_contrary_evidence() {
        let studio = sample_account(
            "studio",
            "Studio",
            false,
            EndpointAccountRole::Source,
            "c1",
            Some("corr-1"),
            Some(DisclosedPathKind::DirectQuic),
            Some(DisclosedPathKind::RelayQuic),
            DisclosedBackupEvidence::Complete,
            Some(1_000),
        );
        let nas = sample_account(
            "nas",
            "NAS",
            false,
            EndpointAccountRole::Target,
            "c2",
            Some("corr-1"),
            None, // Primary unknown/missing
            None,
            DisclosedBackupEvidence::Incomplete, // Backup evidence incomplete
            None,
        );
        assert_eq!(
            accounts_agree(&studio, &nas),
            ReconciliationAgreement::Agreed
        );
    }

    #[test]
    fn unknown_direction_is_never_filed_under_outgoing_or_incoming() {
        let conn = DisclosedConnection {
            connection_id: "c1".to_owned(),
            correlation_id: Some("0123456789abcdef0123456789abcdef".to_owned()),
            state: DisclosedConnectionState::Active,
            primary: Some(DisclosedPath {
                path_id: "p1".to_owned(),
                kind: DisclosedPathKind::DirectQuic,
                reporter_leg_carrier: None,
                peer_leg_carrier: None,
                latency: None,
            }),
            backups: Vec::new(),
            backup_evidence: DisclosedBackupEvidence::Complete,
            detail_ref: None,
        };
        assert!(
            AttributedConnectionAccount::from_disclosed(
                &conn,
                "studio",
                "Studio",
                DisclosedDirection::Unknown,
                Some(1_000),
            )
            .is_none(),
            "DisclosedDirection::Unknown must not be filed under outgoing or incoming"
        );
        assert_eq!(
            AttributedConnectionAccount::from_disclosed(
                &conn,
                "studio",
                "Studio",
                DisclosedDirection::Outgoing,
                Some(1_000),
            )
            .unwrap()
            .endpoint_role,
            EndpointAccountRole::Source
        );
        assert_eq!(
            AttributedConnectionAccount::from_disclosed(
                &conn,
                "nas",
                "NAS",
                DisclosedDirection::Incoming,
                Some(1_000),
            )
            .unwrap()
            .endpoint_role,
            EndpointAccountRole::Target
        );
    }

    #[test]
    fn from_local_uses_local_observation_age_not_idle_response_age() {
        let mut primary = shaman_protocol::PathInstance::new(
            "path-out-1",
            shaman_protocol::ServingPathKind::DirectQuic,
        );
        primary.last_response_age_ms = Some(45_000);
        let record = LiveConnectionRecord {
            connection_id: "conn-out-1".to_owned(),
            correlation_id: Some("corr-idle".to_owned()),
            direction: ConnectionDirection::Outgoing,
            peer_fingerprint: "studio".to_owned(),
            remote_alias: Some("Studio".to_owned()),
            peer_id: None,
            primary: Some(primary),
            backups: Vec::new(),
            backup_evidence: shaman_protocol::BackupEvidence::Complete,
            work_state: ConnectionWorkState::Idle,
            subscriptions: Vec::new(),
            missing_evidence: Vec::new(),
        };
        let account =
            AttributedConnectionAccount::from_local(&record, "local", "This machine", Some(0));
        assert_eq!(account.observation_age_ms, Some(0));
        assert_eq!(account.age_label(), "just now");
    }

    #[test]
    fn remote_detail_status_notes_never_mention_version_or_floor() {
        for status in [
            RemoteConnectionDetailStatus::Loaded,
            RemoteConnectionDetailStatus::ReferenceExpired,
            RemoteConnectionDetailStatus::AccessRestricted,
            RemoteConnectionDetailStatus::ReporterNeedsUpdate,
            RemoteConnectionDetailStatus::LocalNeedsUpdate,
            RemoteConnectionDetailStatus::NoExistingConnection,
            RemoteConnectionDetailStatus::Unavailable,
        ] {
            let note = remote_detail_status_note(status, "Studio");
            let lower = note.to_ascii_lowercase();
            assert!(!lower.contains("version"), "note leaked version: {note}");
            assert!(!lower.contains("floor"), "note leaked floor: {note}");
        }
    }

    #[test]
    fn redacted_remote_connection_diagnostics_excludes_identifiers_even_after_reveal() {
        use shaman_protocol::{
            DisclosedAddress, DisclosedAddressKind, DisclosedAddressSource, DisclosedBackupPath,
            DisclosedBackupPathDetail, DisclosedBackupState, DisclosedConnectionState,
            DisclosedInterface, DisclosedInterfaceKind, DisclosedObservationKind,
            DisclosedOptionalObservation, DisclosedPath, DisclosedPathDetail, DisclosedPathKind,
            DisclosedRelayLegCarrier,
        };

        let conn = DisclosedConnection {
            connection_id: "c1".to_owned(),
            correlation_id: None,
            state: DisclosedConnectionState::Active,
            primary: Some(DisclosedPath {
                path_id: "p1".to_owned(),
                kind: DisclosedPathKind::RelayQuic,
                reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                peer_leg_carrier: Some(DisclosedRelayLegCarrier::WebSocket),
                latency: None,
            }),
            backups: vec![DisclosedBackupPath {
                path_id: "p2".to_owned(),
                kind: DisclosedPathKind::DirectQuic,
                reporter_leg_carrier: None,
                peer_leg_carrier: None,
                state: DisclosedBackupState::Ready,
                latency: None,
            }],
            backup_evidence: DisclosedBackupEvidence::Complete,
            detail_ref: Some("dref-secret-token-123".to_owned()),
        };
        let detail = DisclosedConnectionDetail {
            reporter_fingerprint: "aa".repeat(32),
            reporter_name: Some("Studio-Secret".to_owned()),
            direction: DisclosedDirection::Outgoing,
            peer_fingerprint: "bb".repeat(32),
            peer_name: "NAS-Secret".to_owned(),
            connection_id: "c1".to_owned(),
            state: DisclosedConnectionState::Active,
            primary: Some(DisclosedPathDetail {
                path_id: "p1".to_owned(),
                kind: DisclosedPathKind::RelayQuic,
                reporter_leg_carrier: Some(DisclosedRelayLegCarrier::Udp),
                peer_leg_carrier: Some(DisclosedRelayLegCarrier::WebSocket),
                last_response_age_ms: Some(1200),
                latency_state: DisclosedLatencyState::Measured,
                latency_ms: Some(24),
            }),
            backups: vec![DisclosedBackupPathDetail {
                path_id: "p2".to_owned(),
                kind: DisclosedPathKind::DirectQuic,
                reporter_leg_carrier: None,
                peer_leg_carrier: None,
                state: DisclosedBackupState::Ready,
                last_validation_age_ms: Some(5000),
                latency_state: DisclosedLatencyState::Measured,
                latency_ms: Some(8),
            }],
            backup_evidence: DisclosedBackupEvidence::Complete,
            addresses: vec![
                DisclosedAddress {
                    kind: DisclosedAddressKind::Direct,
                    value: "192.168.42.99:4433".to_owned(),
                    source: DisclosedAddressSource::OfferedWay,
                },
                DisclosedAddress {
                    kind: DisclosedAddressKind::Relay,
                    value: "https://relay.private.example".to_owned(),
                    source: DisclosedAddressSource::OfferedWay,
                },
            ],
            interfaces: vec![DisclosedInterface {
                interface_name: Some("en0".to_owned()),
                interface_index: Some(4),
                kind: DisclosedInterfaceKind::Wifi,
                detail: Some("Wi-Fi: CorpOffice5G".to_owned()),
            }],
            observations: vec![DisclosedOptionalObservation {
                kind: DisclosedObservationKind::Tailscale,
                attribution: "Reported by Studio-Secret · Tailscale".to_owned(),
                value: "100.64.0.9".to_owned(),
            }],
            next_detail_ref: Some("dref-next-456".to_owned()),
        };

        let text = format_redacted_remote_connection_diagnostics(
            DisclosedDirection::Outgoing,
            &conn,
            false,
            false,
            Some(3000),
            Some(&detail),
        );
        assert!(text.contains("Relay · QUIC"));
        assert!(text.contains("UDP on reporter"));
        assert!(text.contains("WebSocket on peer"));
        assert!(text.contains("24 ms"));
        assert!(text.contains("8 ms"));
        for forbidden in [
            "192.168.42.99",
            "relay.private.example",
            "en0",
            "CorpOffice5G",
            "100.64.0.9",
            "Studio-Secret",
            "NAS-Secret",
            &"aa".repeat(32),
            &"bb".repeat(32),
            "dref-secret-token-123",
            "dref-next-456",
        ] {
            assert!(
                !text.contains(forbidden),
                "redacted diagnostics leaked `{forbidden}`:\n{text}"
            );
        }
    }
}
