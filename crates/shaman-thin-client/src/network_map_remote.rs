//! Authorised remote network topology projection for the iPhone network map
//! (Spec #1276 Phase 4, #1250, #1251, #1275, #1297, #1298, #1299, #1303).
//!
//! Reuses `shaman_client_model::network_topology` reconciliation, coverage,
//! latency, history, and redacted diagnostics formatting so the Rust core owns
//! every word, symbol, eligibility flag, and accessibility label.

use std::collections::{BTreeMap, HashMap, HashSet};

use shaman_client_model::network_topology::{
    AttributedConnectionAccount, DISCOVERED_MACHINE_BADGE, DISCOVERED_NO_ACCESS_NOTE,
    LOCAL_PRECEDENCE_NOTE, PARTIAL_COVERAGE_NOTE, REMOTE_EMPTY_HISTORY_NOTE,
    REMOTE_HISTORY_GAP_NOTE, REMOTE_LATENCY_LOCAL_ONLY_NOTE, REMOTE_STALE_NOTE,
    REPORTS_AGREE_LABEL, REPORTS_DIFFER_LABEL, ReconciledConnection, ReconciledDirectedPairing,
    UNMATCHED_ACCOUNTS_NOTE, coverage_entry_label, coverage_summary_label,
    disclosed_connectivity_label, disclosed_detail_latency_label, disclosed_direction_label,
    disclosed_edge_label, disclosed_latency_label, disclosed_stale_edge_label,
    format_observation_age, format_remote_redacted_diagnostics, reconcile_directed_pairing,
    remote_detail_status_note, reported_by_label, reports_differ_summary,
};
use shaman_protocol::{
    DisclosedAddress, DisclosedAddressKind, DisclosedAddressSource, DisclosedBackupEvidence,
    DisclosedBackupPath, DisclosedBackupPathDetail, DisclosedBackupState, DisclosedConnection,
    DisclosedConnectionDetail, DisclosedConnectionState, DisclosedConnectivity, DisclosedDirection,
    DisclosedHistoryEvent, DisclosedInterface, DisclosedInterfaceKind, DisclosedLatencyState,
    DisclosedObservationKind, DisclosedOptionalObservation, DisclosedPath, DisclosedPathDetail,
    DisclosedPathKind, LiveConnectionRecord, RemoteConnectionDetailStatus,
    RemoteNetworkTopologySnapshot, RemoteTopologyReport, ReporterCoverage, ReporterCoverageState,
    ServingPathKind, format_elapsed_age,
};

/// Shared heading for revealed remote connection details (used by both
/// `NetworkMapWords` and `format_remote_connection_details`).
pub(crate) const REMOTE_DETAILS_HEADING: &str = "Reported connection details";

use crate::{
    network_map::{
        NetworkMapBackupObservation, NetworkMapHistoryEvent, NetworkMapPathKind,
        THIS_IPHONE_NODE_ID,
    },
    remote_topology::encode_detail_target_id,
};

/// Coverage standing for one distinct paired outgoing server on the iPhone map.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapReporterCoverageState {
    Reporting,
    NoExistingConnection,
    AccessRestricted,
    ReporterNeedsUpdate,
    LocalNeedsUpdate,
    Unavailable,
    Stale,
    Delayed,
}

impl From<ReporterCoverageState> for NetworkMapReporterCoverageState {
    fn from(state: ReporterCoverageState) -> Self {
        match state {
            ReporterCoverageState::Reporting => Self::Reporting,
            ReporterCoverageState::NoExistingConnection => Self::NoExistingConnection,
            ReporterCoverageState::AccessRestricted => Self::AccessRestricted,
            ReporterCoverageState::ReporterNeedsUpdate => Self::ReporterNeedsUpdate,
            ReporterCoverageState::LocalNeedsUpdate => Self::LocalNeedsUpdate,
            ReporterCoverageState::Unavailable => Self::Unavailable,
            ReporterCoverageState::Stale => Self::Stale,
            ReporterCoverageState::Delayed => Self::Delayed,
        }
    }
}

impl From<NetworkMapReporterCoverageState> for ReporterCoverageState {
    fn from(state: NetworkMapReporterCoverageState) -> Self {
        match state {
            NetworkMapReporterCoverageState::Reporting => Self::Reporting,
            NetworkMapReporterCoverageState::NoExistingConnection => Self::NoExistingConnection,
            NetworkMapReporterCoverageState::AccessRestricted => Self::AccessRestricted,
            NetworkMapReporterCoverageState::ReporterNeedsUpdate => Self::ReporterNeedsUpdate,
            NetworkMapReporterCoverageState::LocalNeedsUpdate => Self::LocalNeedsUpdate,
            NetworkMapReporterCoverageState::Unavailable => Self::Unavailable,
            NetworkMapReporterCoverageState::Stale => Self::Stale,
            NetworkMapReporterCoverageState::Delayed => Self::Delayed,
        }
    }
}

/// One paired server's reporting coverage entry shown in the coverage sheet.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapReporterCoverage {
    pub reporter_id: String,
    pub reporter_name: String,
    pub state: NetworkMapReporterCoverageState,
    pub status_label: String,
    pub stale: bool,
    pub delayed: bool,
    pub stale_note: Option<String>,
    pub last_progress_age_label: Option<String>,
    pub disclosed_relationship_count: u32,
    pub accessibility_label: String,
}

/// One endpoint's attributed observation of a single connection, preserving
/// source name, observation age, and its own path/backup summary intact.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapAttributedAccount {
    pub source_name: String,
    pub age_label: String,
    pub heading_label: String,
    pub inline_summary: String,
    pub summary: String,
    pub latency_label: String,
    pub is_local: bool,
    pub can_reveal_details: bool,
    pub detail_target_id: Option<String>,
}

/// One related machine linked to a server or discovered machine in the
/// inspector (core-resolved so Swift never folds `source_id`/`target_id`).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapRelatedMachine {
    pub id: String,
    pub name: String,
}

/// One reconciled connection on a reported remote directed relationship.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapRemoteConnection {
    pub id: String,
    pub badge: String,
    pub inspector_title: String,
    pub state_label: String,
    pub route_label: String,
    pub backup_label: String,
    pub latency_label: String,
    pub reports_differ: bool,
    pub reconciliation_label: Option<String>,
    pub accounts: Vec<NetworkMapAttributedAccount>,
    pub can_reveal_details: bool,
    pub detail_target_id: Option<String>,
    pub accessibility_label: String,
}

/// One reconciled directed relationship reported by one or more authorised
/// servers (between paired servers or involving a report-only machine).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapRemoteRelationship {
    pub id: String,
    pub source_id: String,
    pub source_name: String,
    pub target_id: String,
    pub target_name: String,
    pub direction_label: String,
    pub connectivity_label: String,
    pub edge_label: String,
    pub edge_dashed: bool,
    pub edge_muted: bool,
    pub stale: bool,
    pub stale_note: Option<String>,
    pub has_disagreement: bool,
    pub disagreement_summary: Option<String>,
    pub unmatched_note: Option<String>,
    pub count_label: String,
    pub reporters: Vec<String>,
    pub connections: Vec<NetworkMapRemoteConnection>,
    pub recent_changes: Vec<NetworkMapHistoryEvent>,
    pub history_gap_note: Option<String>,
    pub empty_history_note: String,
    pub latency_local_only_note: String,
    pub accessibility_label: String,
}

/// One machine discovered only through an authorised server's report (never
/// paired with this iPhone; grants no session, pairing, or admin access).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapRemoteMachine {
    pub id: String,
    pub name: String,
    pub badge: String,
    pub symbol_name: String,
    pub node_detail: String,
    pub graph_detail: String,
    pub collapsed_summary: String,
    pub no_access_note: String,
    pub reported_by_labels: Vec<String>,
    pub stale: bool,
    pub stale_note: Option<String>,
    pub relationships: Vec<NetworkMapRemoteRelationship>,
    pub related_machines: Vec<NetworkMapRelatedMachine>,
    pub accessibility_label: String,
}

/// Outcome of an on-demand remote connection detail reveal (`#1298`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapRemoteDetailStatus {
    Loaded,
    ReferenceExpired,
    AccessRestricted,
    ReporterNeedsUpdate,
    LocalNeedsUpdate,
    NoExistingConnection,
    Unavailable,
}

impl From<RemoteConnectionDetailStatus> for NetworkMapRemoteDetailStatus {
    fn from(status: RemoteConnectionDetailStatus) -> Self {
        match status {
            RemoteConnectionDetailStatus::Loaded => Self::Loaded,
            RemoteConnectionDetailStatus::ReferenceExpired => Self::ReferenceExpired,
            RemoteConnectionDetailStatus::AccessRestricted => Self::AccessRestricted,
            RemoteConnectionDetailStatus::ReporterNeedsUpdate => Self::ReporterNeedsUpdate,
            RemoteConnectionDetailStatus::LocalNeedsUpdate => Self::LocalNeedsUpdate,
            RemoteConnectionDetailStatus::NoExistingConnection => Self::NoExistingConnection,
            RemoteConnectionDetailStatus::Unavailable => Self::Unavailable,
        }
    }
}

/// One attributed desktop network observation (such as a Tailscale report)
/// revealed strictly during inspection (`#1251`, `#1289`, `#1298`).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapRemoteObservation {
    pub kind_label: String,
    pub attribution: String,
    pub heading_label: String,
    pub value: String,
    /// Present for desktop Tailscale observations to keep exact flow carriage
    /// explicitly unknown (`#1251`).
    pub flow_carriage_note: Option<String>,
}

/// Scoped remote connection details returned strictly on explicit reveal during
/// inspection and cleared on leaving inspection or revocation (`#1298`).
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapRemoteConnectionDetails {
    pub status: NetworkMapRemoteDetailStatus,
    pub status_note: Option<String>,
    pub heading: String,
    pub attribution_label: String,
    pub primary_detail: Option<String>,
    pub backup_details: Vec<String>,
    pub addresses: Vec<String>,
    pub interfaces: Vec<String>,
    pub observations: Vec<NetworkMapRemoteObservation>,
    pub empty_message: Option<String>,
}

/// Neutral UniFFI direction for projecting remote topology inputs in fakes/tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapRemoteDirection {
    Outgoing,
    Incoming,
    Unknown,
}

impl From<NetworkMapRemoteDirection> for DisclosedDirection {
    fn from(dir: NetworkMapRemoteDirection) -> Self {
        match dir {
            NetworkMapRemoteDirection::Outgoing => Self::Outgoing,
            NetworkMapRemoteDirection::Incoming => Self::Incoming,
            NetworkMapRemoteDirection::Unknown => Self::Unknown,
        }
    }
}

/// Neutral UniFFI coarse connectivity for projecting remote topology inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapRemoteConnectivity {
    Connected,
    Idle,
    Unavailable,
    Unknown,
}

impl From<NetworkMapRemoteConnectivity> for DisclosedConnectivity {
    fn from(conn: NetworkMapRemoteConnectivity) -> Self {
        match conn {
            NetworkMapRemoteConnectivity::Connected => Self::Connected,
            NetworkMapRemoteConnectivity::Idle => Self::Idle,
            NetworkMapRemoteConnectivity::Unavailable => Self::Unavailable,
            NetworkMapRemoteConnectivity::Unknown => Self::Unknown,
        }
    }
}

/// Neutral UniFFI input for one paired server's coverage entry.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapReporterCoverageInput {
    pub reporter_id: String,
    pub reporter_name: String,
    pub state: NetworkMapReporterCoverageState,
    pub stale: bool,
    pub delayed: bool,
    pub last_progress_age_ms: Option<u64>,
    pub disclosed_relationship_count: u32,
}

/// Neutral UniFFI input for one disclosed remote connection.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapRemoteConnectionInput {
    pub connection_id: String,
    pub correlation_id: Option<String>,
    pub draining: bool,
    pub primary_kind: Option<NetworkMapPathKind>,
    pub primary_latency_ms: Option<u64>,
    pub primary_latency_age_ms: Option<u64>,
    pub primary_latency_awaiting: bool,
    pub backups: Vec<NetworkMapBackupObservation>,
    pub backup_evidence_complete: bool,
    pub can_reveal_details: bool,
}

/// Neutral UniFFI input for one disclosed remote relationship.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapRemoteRelationshipInput {
    pub direction: NetworkMapRemoteDirection,
    pub peer_fingerprint: String,
    pub peer_name: String,
    pub connectivity: NetworkMapRemoteConnectivity,
    pub connections: Vec<NetworkMapRemoteConnectionInput>,
    pub recent_changes: Vec<NetworkMapHistoryEvent>,
    pub history_truncated: bool,
}

/// Neutral UniFFI input for one reporting server's remote topology report.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapRemoteReportInput {
    pub reporter_fingerprint: String,
    pub reporter_name: String,
    pub stale: bool,
    pub delayed: bool,
    pub last_progress_age_ms: Option<u64>,
    pub history_gap: bool,
    pub relationships: Vec<NetworkMapRemoteRelationshipInput>,
}

/// Per-local-connection reconciliation overlay produced when a paired server
/// also reports its incoming side of `This iPhone -> Server`.
#[derive(Clone, Debug, Default)]
pub(crate) struct LocalConnectionReconciliation {
    pub badge: Option<String>,
    pub summary: Option<String>,
    pub note: Option<String>,
    pub accounts: Vec<NetworkMapAttributedAccount>,
}

/// Result of projecting the full remote topology layer alongside local servers.
#[derive(Clone, Debug, Default)]
pub(crate) struct ProjectedRemoteTopology {
    pub coverage_summary: String,
    pub coverage_note: String,
    pub coverage: Vec<NetworkMapReporterCoverage>,
    pub remote_machines: Vec<NetworkMapRemoteMachine>,
    pub remote_relationships: Vec<NetworkMapRemoteRelationship>,
    /// All currently live, non-stale remote detail target IDs so Swift checks
    /// membership directly without folding over snapshots.
    pub live_remote_detail_target_ids: Vec<String>,
    /// Keyed by `paired_server_fingerprint`.
    pub server_remote_relationships: HashMap<String, Vec<NetworkMapRemoteRelationship>>,
    /// Keyed by `paired_server_fingerprint`.
    pub server_related_machines: HashMap<String, Vec<NetworkMapRelatedMachine>>,
    /// Keyed by `(paired_server_fingerprint, local_connection_id)`.
    pub local_reconciliation: HashMap<(String, String), LocalConnectionReconciliation>,
    /// Keyed by `paired_server_fingerprint` when both endpoints report without
    /// a shared `correlation_id`.
    pub server_unmatched_notes: HashMap<String, String>,
}

/// Formats an on-demand remote connection detail response into a finished
/// UniFFI record with core-owned words and desktop Tailscale attribution.
pub(crate) fn format_remote_connection_details(
    status: RemoteConnectionDetailStatus,
    detail: Option<DisclosedConnectionDetail>,
    reporter_name: &str,
) -> NetworkMapRemoteConnectionDetails {
    if status != RemoteConnectionDetailStatus::Loaded {
        return NetworkMapRemoteConnectionDetails {
            status: status.into(),
            status_note: Some(remote_detail_status_note(status, reporter_name)),
            heading: REMOTE_DETAILS_HEADING.to_owned(),
            attribution_label: reported_by_label(reporter_name),
            primary_detail: None,
            backup_details: Vec::new(),
            addresses: Vec::new(),
            interfaces: Vec::new(),
            observations: Vec::new(),
            empty_message: None,
        };
    }

    let Some(detail) = detail else {
        return NetworkMapRemoteConnectionDetails {
            status: NetworkMapRemoteDetailStatus::Unavailable,
            status_note: Some(remote_detail_status_note(
                RemoteConnectionDetailStatus::Unavailable,
                reporter_name,
            )),
            heading: REMOTE_DETAILS_HEADING.to_owned(),
            attribution_label: reported_by_label(reporter_name),
            primary_detail: None,
            backup_details: Vec::new(),
            addresses: Vec::new(),
            interfaces: Vec::new(),
            observations: Vec::new(),
            empty_message: None,
        };
    };

    let source_name = if !reporter_name.trim().is_empty() {
        reporter_name
    } else {
        detail
            .reporter_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("server")
    };
    let primary_detail = detail.primary.as_ref().map(|p| {
        let mut parts = vec![p.kind.label().to_owned()];
        let lat = disclosed_detail_latency_label(p.latency_state, p.latency_ms);
        parts.push(format!("latency {lat}"));
        if let Some(age) = p.last_response_age_ms {
            parts.push(format!("last response {}", format_elapsed_age(age)));
        }
        parts.join(" · ")
    });
    let backup_details: Vec<String> = detail
        .backups
        .iter()
        .map(|b| {
            let mut parts = vec![b.kind.label().to_owned(), b.state.label().to_owned()];
            let lat = disclosed_detail_latency_label(b.latency_state, b.latency_ms);
            parts.push(format!("latency {lat}"));
            if let Some(age) = b.last_validation_age_ms {
                parts.push(format!("validated {}", format_elapsed_age(age)));
            }
            parts.join(" · ")
        })
        .collect();
    let addresses: Vec<String> = detail
        .addresses
        .iter()
        .map(|a| format!("{} · {} ({})", a.kind.label(), a.value, a.source.label()))
        .collect();
    let interfaces: Vec<String> = detail
        .interfaces
        .iter()
        .map(|iface| {
            let mut parts = Vec::new();
            if let Some(name) = iface.interface_name.as_deref().filter(|s| !s.is_empty()) {
                parts.push(name.to_owned());
            }
            parts.push(iface.kind.label().to_owned());
            if let Some(d) = iface.detail.as_deref().filter(|s| !s.is_empty()) {
                parts.push(d.to_owned());
            }
            parts.join(" · ")
        })
        .collect();
    let observations: Vec<NetworkMapRemoteObservation> = detail
        .observations
        .iter()
        .map(|obs| {
            let flow_carriage_note = (obs.kind == DisclosedObservationKind::Tailscale).then(|| {
                "Attributed desktop Tailscale report. Exact flow carriage is unknown.".to_owned()
            });
            let attribution = if obs.attribution.trim().is_empty() {
                reported_by_label(source_name)
            } else {
                obs.attribution.clone()
            };
            let kind_label = obs.kind.label().to_owned();
            let heading_label = format!("{kind_label} · {attribution}");
            NetworkMapRemoteObservation {
                kind_label,
                attribution,
                heading_label,
                value: obs.value.clone(),
                flow_carriage_note,
            }
        })
        .collect();
    let empty_message = (primary_detail.is_none()
        && backup_details.is_empty()
        && addresses.is_empty()
        && interfaces.is_empty()
        && observations.is_empty())
    .then(|| "No additional technical details available for this connection.".to_owned());

    NetworkMapRemoteConnectionDetails {
        status: NetworkMapRemoteDetailStatus::Loaded,
        status_note: None,
        heading: REMOTE_DETAILS_HEADING.to_owned(),
        attribution_label: reported_by_label(source_name),
        primary_detail,
        backup_details,
        addresses,
        interfaces,
        observations,
        empty_message,
    }
}

/// Projects remote coverage, report-only machines, reconciled remote
/// relationships, and local-vs-remote reconciliation overlays.
#[allow(clippy::too_many_arguments)]
pub(crate) fn project_remote_topology<F>(
    local_phone_fingerprint: &str,
    paired_servers: &[(String, String)],
    local_live_by_fp: &HashMap<&str, Vec<&LiveConnectionRecord>>,
    remote_snapshot: &RemoteNetworkTopologySnapshot,
    can_reveal: F,
) -> ProjectedRemoteTopology
where
    F: Fn(&str, DisclosedDirection, &str, &str) -> bool,
{
    let paired_names: HashMap<&str, &str> = paired_servers
        .iter()
        .map(|(fp, name)| (fp.as_str(), name.as_str()))
        .collect();

    // Build distinct paired-server coverage list. If the hub hasn't populated
    // coverage entries for every paired server yet (e.g. before first tick or
    // in local-only projections), synthesize `NoExistingConnection` entries so
    // the count always matches distinct paired outgoing servers.
    let coverage_entries: Vec<ReporterCoverage> = if remote_snapshot.coverage.is_empty() {
        paired_servers
            .iter()
            .map(|(fp, name)| ReporterCoverage {
                reporter_fingerprint: fp.clone(),
                reporter_name: name.clone(),
                state: ReporterCoverageState::NoExistingConnection,
                disclosed_relationship_count: 0,
                stale: false,
                delayed: false,
                last_progress_age_ms: None,
                expires_in_ms: None,
            })
            .collect()
    } else {
        let mut by_fp: HashMap<&str, &ReporterCoverage> = HashMap::new();
        for entry in &remote_snapshot.coverage {
            by_fp.insert(entry.reporter_fingerprint.as_str(), entry);
        }
        paired_servers
            .iter()
            .map(|(fp, name)| {
                if let Some(existing) = by_fp.get(fp.as_str()) {
                    (*existing).clone()
                } else {
                    ReporterCoverage {
                        reporter_fingerprint: fp.clone(),
                        reporter_name: name.clone(),
                        state: ReporterCoverageState::NoExistingConnection,
                        disclosed_relationship_count: 0,
                        stale: false,
                        delayed: false,
                        last_progress_age_ms: None,
                        expires_in_ms: None,
                    }
                }
            })
            .collect()
    };

    let coverage_summary = coverage_summary_label(&coverage_entries);
    let coverage: Vec<NetworkMapReporterCoverage> = coverage_entries
        .iter()
        .map(|entry| {
            let status_label = coverage_entry_label(entry);
            let stale_note = entry.stale.then(|| REMOTE_STALE_NOTE.to_owned());
            let last_progress_age_label = entry
                .last_progress_age_ms
                .map(|ms| format!("Updated {}", format_elapsed_age(ms)));
            let accessibility_label = format!("{}, {status_label}", entry.reporter_name);
            NetworkMapReporterCoverage {
                reporter_id: entry.reporter_fingerprint.clone(),
                reporter_name: entry.reporter_name.clone(),
                state: entry.state.into(),
                status_label,
                stale: entry.stale,
                delayed: entry.delayed,
                stale_note,
                last_progress_age_label,
                disclosed_relationship_count: entry.disclosed_relationship_count,
                accessibility_label,
            }
        })
        .collect();

    // Group remote disclosed relationships by directed pairing `(source_fp, target_fp)`.
    struct DirectedReportEntry<'a> {
        report: &'a RemoteTopologyReport,
        direction: DisclosedDirection,
        peer_fingerprint: &'a str,
        connectivity: DisclosedConnectivity,
        connections: &'a [DisclosedConnection],
        recent_changes: &'a [DisclosedHistoryEvent],
        history_truncated: bool,
    }

    let mut known_names: HashMap<String, String> = HashMap::new();
    known_names.insert(local_phone_fingerprint.to_owned(), "This iPhone".to_owned());
    known_names.insert(THIS_IPHONE_NODE_ID.to_owned(), "This iPhone".to_owned());
    for (fp, name) in paired_servers {
        known_names.insert(fp.clone(), name.clone());
    }

    let mut directed_groups: BTreeMap<(String, String), Vec<DirectedReportEntry<'_>>> =
        BTreeMap::new();
    let mut discovered_reporters: BTreeMap<String, Vec<(String, Option<u64>, bool)>> =
        BTreeMap::new();

    for report in &remote_snapshot.reports {
        if !paired_names.contains_key(report.reporter_fingerprint.as_str()) {
            continue;
        }
        known_names
            .entry(report.reporter_fingerprint.clone())
            .or_insert_with(|| report.reporter_name.clone());

        for rel in &report.relationships {
            if !known_names.contains_key(&rel.peer_fingerprint) && !rel.peer_name.trim().is_empty()
            {
                known_names.insert(rel.peer_fingerprint.clone(), rel.peer_name.clone());
            }

            if rel.peer_fingerprint != local_phone_fingerprint
                && !paired_names.contains_key(rel.peer_fingerprint.as_str())
            {
                let entries = discovered_reporters
                    .entry(rel.peer_fingerprint.clone())
                    .or_default();
                if !entries
                    .iter()
                    .any(|(name, _, _)| name == &report.reporter_name)
                {
                    entries.push((
                        report.reporter_name.clone(),
                        report.last_progress_age_ms,
                        report.stale,
                    ));
                }
            }

            let (source_fp, target_fp) = match rel.direction {
                DisclosedDirection::Outgoing => (
                    report.reporter_fingerprint.clone(),
                    rel.peer_fingerprint.clone(),
                ),
                DisclosedDirection::Incoming => (
                    rel.peer_fingerprint.clone(),
                    report.reporter_fingerprint.clone(),
                ),
                DisclosedDirection::Unknown => (
                    report.reporter_fingerprint.clone(),
                    rel.peer_fingerprint.clone(),
                ),
            };

            directed_groups
                .entry((source_fp, target_fp))
                .or_default()
                .push(DirectedReportEntry {
                    report,
                    direction: rel.direction,
                    peer_fingerprint: rel.peer_fingerprint.as_str(),
                    connectivity: rel.connectivity,
                    connections: rel.connections.as_slice(),
                    recent_changes: rel.recent_changes.as_slice(),
                    history_truncated: rel.history_truncated,
                });
        }
    }

    let mut local_reconciliation: HashMap<(String, String), LocalConnectionReconciliation> =
        HashMap::new();
    let mut server_unmatched_notes: HashMap<String, String> = HashMap::new();
    let mut remote_relationships: Vec<NetworkMapRemoteRelationship> = Vec::new();
    let mut machine_rel_counts: HashMap<String, (usize, bool)> = HashMap::new();

    for ((source_fp, target_fp), entries) in directed_groups {
        // Case 1: `This iPhone -> Paired Server` reported from the server's
        // incoming perspective. Reconcile against this iPhone's own local
        // observations with local precedence!
        if source_fp == local_phone_fingerprint && paired_names.contains_key(target_fp.as_str()) {
            let local_records = local_live_by_fp
                .get(target_fp.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let source_accounts: Vec<AttributedConnectionAccount> = local_records
                .iter()
                .map(|rec| {
                    AttributedConnectionAccount::from_local(
                        rec,
                        local_phone_fingerprint,
                        "This iPhone",
                        Some(0),
                    )
                })
                .collect();
            let mut target_accounts = Vec::new();
            let mut latency_by_remote_conn: HashMap<(String, String), String> = HashMap::new();
            let mut detail_target_by_remote_conn: HashMap<
                (String, String),
                (bool, Option<String>),
            > = HashMap::new();

            for entry in &entries {
                if entry.report.stale {
                    continue;
                }
                for conn in entry.connections {
                    if let Some(acc) = AttributedConnectionAccount::from_disclosed(
                        conn,
                        &entry.report.reporter_fingerprint,
                        &entry.report.reporter_name,
                        entry.direction,
                        entry.report.last_progress_age_ms,
                    ) {
                        let key = (
                            entry.report.reporter_fingerprint.clone(),
                            conn.connection_id.clone(),
                        );
                        latency_by_remote_conn.insert(
                            key.clone(),
                            disclosed_latency_label(
                                conn.primary.as_ref().and_then(|p| p.latency.as_ref()),
                            ),
                        );
                        let revealable = can_reveal(
                            &entry.report.reporter_fingerprint,
                            entry.direction,
                            entry.peer_fingerprint,
                            &conn.connection_id,
                        );
                        let target_id = revealable.then(|| {
                            encode_detail_target_id(
                                &entry.report.reporter_fingerprint,
                                entry.direction,
                                entry.peer_fingerprint,
                                &conn.connection_id,
                            )
                        });
                        detail_target_by_remote_conn.insert(key, (revealable, target_id));
                        target_accounts.push(acc);
                    }
                }
            }

            let reconciled = reconcile_directed_pairing(
                source_fp.clone(),
                target_fp.clone(),
                source_accounts,
                target_accounts,
            );
            if reconciled.exact_connection_count.is_none() {
                server_unmatched_notes
                    .insert(target_fp.clone(), UNMATCHED_ACCOUNTS_NOTE.to_owned());
            }
            for conn in &reconciled.connections {
                if let ReconciledConnection::Matched {
                    primary_account,
                    secondary_account,
                    ..
                } = conn
                    && primary_account.is_local
                {
                    let peer_key = (
                        secondary_account.source_fingerprint.clone(),
                        secondary_account.connection_id.clone(),
                    );
                    let peer_latency = latency_by_remote_conn
                        .get(&peer_key)
                        .cloned()
                        .unwrap_or_else(|| "Unavailable".to_owned());
                    let (peer_revealable, peer_detail_target) = detail_target_by_remote_conn
                        .get(&peer_key)
                        .cloned()
                        .unwrap_or((false, None));
                    let reports_differ = conn.reports_differ();
                    let badge = Some(if reports_differ {
                        REPORTS_DIFFER_LABEL.to_owned()
                    } else {
                        REPORTS_AGREE_LABEL.to_owned()
                    });
                    let summary = reports_differ
                        .then(|| reports_differ_summary(primary_account, secondary_account));
                    let note = reports_differ.then(|| LOCAL_PRECEDENCE_NOTE.to_owned());
                    let primary_age = primary_account.age_label();
                    let primary_summary = primary_account.observation_summary();
                    let secondary_age = secondary_account.age_label();
                    let secondary_summary = secondary_account.observation_summary();
                    let accounts = vec![
                        NetworkMapAttributedAccount {
                            heading_label: format!(
                                "{} · {primary_age}",
                                primary_account.source_name
                            ),
                            inline_summary: format!(
                                "{} ({primary_age}) · {primary_summary}",
                                primary_account.source_name
                            ),
                            source_name: primary_account.source_name.clone(),
                            age_label: primary_age,
                            summary: primary_summary,
                            latency_label: "Observed locally".to_owned(),
                            is_local: true,
                            can_reveal_details: false,
                            detail_target_id: None,
                        },
                        NetworkMapAttributedAccount {
                            heading_label: format!(
                                "{} · {secondary_age}",
                                secondary_account.source_name
                            ),
                            inline_summary: format!(
                                "{} ({secondary_age}) · {secondary_summary}",
                                secondary_account.source_name
                            ),
                            source_name: secondary_account.source_name.clone(),
                            age_label: secondary_age,
                            summary: secondary_summary,
                            latency_label: peer_latency,
                            is_local: false,
                            can_reveal_details: peer_revealable,
                            detail_target_id: peer_detail_target,
                        },
                    ];
                    local_reconciliation.insert(
                        (target_fp.clone(), primary_account.connection_id.clone()),
                        LocalConnectionReconciliation {
                            badge,
                            summary,
                            note,
                            accounts,
                        },
                    );
                }
            }
            continue;
        }

        // Case 2: Remote-to-remote directed relationship (between two paired
        // servers, or involving a report-only discovered machine).
        let source_name = known_names
            .get(&source_fp)
            .cloned()
            .unwrap_or_else(|| short_fingerprint(&source_fp));
        let target_name = known_names
            .get(&target_fp)
            .cloned()
            .unwrap_or_else(|| short_fingerprint(&target_fp));

        let mut source_accounts = Vec::new();
        let mut target_accounts = Vec::new();
        let mut latency_by_conn: HashMap<(String, String), String> = HashMap::new();
        let mut reveal_by_conn: HashMap<(String, String), (bool, Option<String>)> = HashMap::new();
        let mut reporters = Vec::new();
        let mut seen_reporters = HashSet::new();
        let mut all_stale = true;
        let mut any_history_gap = false;
        let mut coarse_connectivity = DisclosedConnectivity::Unknown;
        let mut history_events: Vec<NetworkMapHistoryEvent> = Vec::new();
        let mut seen_event_ids: HashSet<String> = HashSet::new();

        for entry in &entries {
            if !entry.report.stale {
                all_stale = false;
            }
            if entry.report.history_gap || entry.history_truncated {
                any_history_gap = true;
            }
            if seen_reporters.insert(entry.report.reporter_fingerprint.clone()) {
                let age = format_observation_age(entry.report.last_progress_age_ms);
                reporters.push(format!(
                    "{} · {age}",
                    reported_by_label(&entry.report.reporter_name)
                ));
            }
            if !entry.report.stale && coarse_connectivity == DisclosedConnectivity::Unknown {
                coarse_connectivity = entry.connectivity;
            } else if !entry.report.stale && entry.connectivity == DisclosedConnectivity::Connected
            {
                coarse_connectivity = DisclosedConnectivity::Connected;
            }

            if !entry.report.stale {
                for conn in entry.connections {
                    let key = (
                        entry.report.reporter_fingerprint.clone(),
                        conn.connection_id.clone(),
                    );
                    latency_by_conn.insert(
                        key.clone(),
                        disclosed_latency_label(
                            conn.primary.as_ref().and_then(|p| p.latency.as_ref()),
                        ),
                    );
                    let revealable = can_reveal(
                        &entry.report.reporter_fingerprint,
                        entry.direction,
                        entry.peer_fingerprint,
                        &conn.connection_id,
                    );
                    let target_id = revealable.then(|| {
                        encode_detail_target_id(
                            &entry.report.reporter_fingerprint,
                            entry.direction,
                            entry.peer_fingerprint,
                            &conn.connection_id,
                        )
                    });
                    reveal_by_conn.insert(key, (revealable, target_id));
                    if let Some(acc) = AttributedConnectionAccount::from_disclosed(
                        conn,
                        &entry.report.reporter_fingerprint,
                        &entry.report.reporter_name,
                        entry.direction,
                        entry.report.last_progress_age_ms,
                    ) {
                        match entry.direction {
                            DisclosedDirection::Outgoing => source_accounts.push(acc),
                            DisclosedDirection::Incoming => target_accounts.push(acc),
                            DisclosedDirection::Unknown => {}
                        }
                    }
                }
            }

            for (idx, ev) in entry.recent_changes.iter().enumerate() {
                if seen_event_ids.insert(ev.event_id.clone()) {
                    let summary = ev.summary_line();
                    let explanation = format!(
                        "{} · {}",
                        reported_by_label(&entry.report.reporter_name),
                        summary
                    );
                    history_events.push(NetworkMapHistoryEvent {
                        sequence: (history_events.len() + idx + 1) as u64,
                        summary,
                        explanation,
                    });
                }
            }
        }

        let reconciled: ReconciledDirectedPairing = reconcile_directed_pairing(
            source_fp.clone(),
            target_fp.clone(),
            source_accounts,
            target_accounts,
        );

        let direction_label =
            disclosed_direction_label(DisclosedDirection::Outgoing, &source_name, &target_name);
        let rel_id = format!("rel:{source_fp}->{target_fp}");

        let mut projected_conns = Vec::with_capacity(reconciled.connections.len());
        for (idx, conn) in reconciled.connections.iter().enumerate() {
            let badge = format_remote_badge(idx);
            let primary = conn.primary_account();
            let secondary = conn.secondary_account();
            let primary_key = (
                primary.source_fingerprint.clone(),
                primary.connection_id.clone(),
            );
            let primary_latency = latency_by_conn
                .get(&primary_key)
                .cloned()
                .unwrap_or_else(|| "Unavailable".to_owned());
            let (primary_revealable, primary_detail_target) = reveal_by_conn
                .get(&primary_key)
                .cloned()
                .unwrap_or((false, None));

            let primary_age = primary.age_label();
            let primary_summary = primary.observation_summary();
            let mut accounts = vec![NetworkMapAttributedAccount {
                heading_label: format!("{} · {primary_age}", primary.source_name),
                inline_summary: format!(
                    "{} ({primary_age}) · {primary_summary}",
                    primary.source_name
                ),
                source_name: primary.source_name.clone(),
                age_label: primary_age,
                summary: primary_summary,
                latency_label: primary_latency.clone(),
                is_local: false,
                can_reveal_details: primary_revealable,
                detail_target_id: primary_detail_target.clone(),
            }];
            if let Some(sec) = secondary {
                let sec_key = (sec.source_fingerprint.clone(), sec.connection_id.clone());
                let sec_latency = latency_by_conn
                    .get(&sec_key)
                    .cloned()
                    .unwrap_or_else(|| "Unavailable".to_owned());
                let (sec_revealable, sec_detail_target) = reveal_by_conn
                    .get(&sec_key)
                    .cloned()
                    .unwrap_or((false, None));
                let sec_age = sec.age_label();
                let sec_summary = sec.observation_summary();
                accounts.push(NetworkMapAttributedAccount {
                    heading_label: format!("{} · {sec_age}", sec.source_name),
                    inline_summary: format!("{} ({sec_age}) · {sec_summary}", sec.source_name),
                    source_name: sec.source_name.clone(),
                    age_label: sec_age,
                    summary: sec_summary,
                    latency_label: sec_latency,
                    is_local: false,
                    can_reveal_details: sec_revealable,
                    detail_target_id: sec_detail_target,
                });
            }

            let reports_differ = conn.reports_differ();
            let reconciliation_label = match (secondary, reports_differ) {
                (Some(sec), true) => Some(reports_differ_summary(primary, sec)),
                (Some(_), false) => Some(REPORTS_AGREE_LABEL.to_owned()),
                (None, _) => None,
            };
            let first_reveal_target = accounts.iter().find_map(|a| a.detail_target_id.clone());
            let can_reveal_any = first_reveal_target.is_some();
            let route_label = if reports_differ {
                REPORTS_DIFFER_LABEL.to_owned()
            } else {
                primary.primary_label()
            };
            let backup_label = primary.backup_summary_label();
            let state_label = primary.state.label().to_owned();
            let inspector_title = format!("{direction_label} · {badge}");
            let accessibility_label = format!(
                "{inspector_title}, {state_label}, {route_label}, {backup_label}, latency {primary_latency}"
            );

            projected_conns.push(NetworkMapRemoteConnection {
                id: format!("{rel_id}#{}", primary.connection_id),
                badge,
                inspector_title,
                state_label,
                route_label,
                backup_label,
                latency_label: primary_latency,
                reports_differ,
                reconciliation_label,
                accounts,
                can_reveal_details: can_reveal_any,
                detail_target_id: first_reveal_target,
                accessibility_label,
            });
        }

        let primary_reporter_name = entries
            .first()
            .map(|e| e.report.reporter_name.as_str())
            .unwrap_or("server");
        let connectivity_label = if all_stale {
            "Stale".to_owned()
        } else {
            disclosed_connectivity_label(coarse_connectivity).to_owned()
        };
        let disagreement_summary = reconciled.connections.iter().find_map(|c| {
            if c.reports_differ() {
                c.secondary_account()
                    .map(|sec| reports_differ_summary(c.primary_account(), sec))
            } else {
                None
            }
        });
        let edge_label = if all_stale {
            disclosed_stale_edge_label(primary_reporter_name)
        } else if reconciled.has_disagreement {
            REPORTS_DIFFER_LABEL.to_owned()
        } else if projected_conns.len() == 1 {
            projected_conns[0].route_label.clone()
        } else if projected_conns.len() > 1 {
            reconciled.count_label()
        } else {
            disclosed_edge_label(coarse_connectivity, primary_reporter_name)
        };
        let edge_dashed = all_stale
            || coarse_connectivity != DisclosedConnectivity::Connected
            || projected_conns.is_empty();
        let edge_muted = all_stale || coarse_connectivity == DisclosedConnectivity::Unavailable;

        let source_node_id = if source_fp == local_phone_fingerprint {
            THIS_IPHONE_NODE_ID.to_owned()
        } else {
            source_fp.clone()
        };
        let target_node_id = if target_fp == local_phone_fingerprint {
            THIS_IPHONE_NODE_ID.to_owned()
        } else {
            target_fp.clone()
        };

        for node_fp in [&source_fp, &target_fp] {
            let entry = machine_rel_counts
                .entry((*node_fp).clone())
                .or_insert((0, false));
            entry.0 += 1;
            entry.1 |= reconciled.has_disagreement;
        }

        let accessibility_label = format!(
            "{direction_label}, {connectivity_label}, {edge_label}, {}",
            reporters.join(", ")
        );

        remote_relationships.push(NetworkMapRemoteRelationship {
            id: rel_id,
            source_id: source_node_id,
            source_name,
            target_id: target_node_id,
            target_name,
            direction_label,
            connectivity_label,
            edge_label,
            edge_dashed,
            edge_muted,
            stale: all_stale,
            stale_note: all_stale.then(|| REMOTE_STALE_NOTE.to_owned()),
            has_disagreement: reconciled.has_disagreement,
            disagreement_summary,
            unmatched_note: reconciled
                .exact_connection_count
                .is_none()
                .then(|| UNMATCHED_ACCOUNTS_NOTE.to_owned()),
            count_label: reconciled.count_label(),
            reporters,
            connections: projected_conns,
            recent_changes: history_events,
            history_gap_note: any_history_gap.then(|| REMOTE_HISTORY_GAP_NOTE.to_owned()),
            empty_history_note: REMOTE_EMPTY_HISTORY_NOTE.to_owned(),
            latency_local_only_note: REMOTE_LATENCY_LOCAL_ONLY_NOTE.to_owned(),
            accessibility_label,
        });
    }

    // Build report-only discovered machines (never paired with this iPhone).
    let mut remote_machines: Vec<NetworkMapRemoteMachine> = Vec::new();
    for (fp, reporters) in discovered_reporters {
        let name = known_names
            .get(&fp)
            .cloned()
            .unwrap_or_else(|| short_fingerprint(&fp));
        let all_stale = reporters.iter().all(|(_, _, stale)| *stale);
        let reported_by_labels: Vec<String> = reporters
            .iter()
            .map(|(rep_name, age_ms, stale)| {
                let age = format_observation_age(*age_ms);
                if *stale {
                    format!("{} · stale ({age})", reported_by_label(rep_name))
                } else {
                    format!("{} · {age}", reported_by_label(rep_name))
                }
            })
            .collect();
        let node_detail = if all_stale {
            "Stale report".to_owned()
        } else if reporters.len() == 1 {
            reported_by_label(&reporters[0].0)
        } else {
            format!("Reported by {} servers", reporters.len())
        };
        let (rel_count, has_disagreement) =
            machine_rel_counts.get(&fp).copied().unwrap_or((0, false));
        let collapsed_summary = if all_stale {
            "Stale report · live claims withdrawn".to_owned()
        } else if has_disagreement {
            format!("{REPORTS_DIFFER_LABEL} · {node_detail}")
        } else if rel_count == 1 {
            format!("1 reported relationship · {node_detail}")
        } else {
            format!("{rel_count} reported relationships · {node_detail}")
        };
        let symbol_name = remote_machine_symbol(&name).to_owned();
        let accessibility_label =
            format!("{name}, {DISCOVERED_MACHINE_BADGE}, {collapsed_summary}");

        let graph_detail = format!("{DISCOVERED_MACHINE_BADGE} · {node_detail}");
        let machine_relationships: Vec<NetworkMapRemoteRelationship> = remote_relationships
            .iter()
            .filter(|rel| rel.source_id == fp || rel.target_id == fp)
            .cloned()
            .collect();
        let related_machines = related_machines_for(&fp, &machine_relationships);

        remote_machines.push(NetworkMapRemoteMachine {
            id: fp,
            name,
            badge: DISCOVERED_MACHINE_BADGE.to_owned(),
            symbol_name,
            node_detail,
            graph_detail,
            collapsed_summary,
            no_access_note: DISCOVERED_NO_ACCESS_NOTE.to_owned(),
            reported_by_labels,
            stale: all_stale,
            stale_note: all_stale.then(|| REMOTE_STALE_NOTE.to_owned()),
            relationships: machine_relationships,
            related_machines,
            accessibility_label,
        });
    }

    let mut server_remote_relationships: HashMap<String, Vec<NetworkMapRemoteRelationship>> =
        HashMap::new();
    let mut server_related_machines: HashMap<String, Vec<NetworkMapRelatedMachine>> =
        HashMap::new();
    for (fp, _) in paired_servers {
        let rels: Vec<NetworkMapRemoteRelationship> = remote_relationships
            .iter()
            .filter(|rel| rel.source_id == *fp || rel.target_id == *fp)
            .cloned()
            .collect();
        let related = related_machines_for(fp, &rels);
        server_remote_relationships.insert(fp.clone(), rels);
        server_related_machines.insert(fp.clone(), related);
    }

    let mut live_targets_set: HashSet<String> = HashSet::new();
    for rel in &remote_relationships {
        if rel.stale {
            continue;
        }
        for conn in &rel.connections {
            if let Some(id) = &conn.detail_target_id {
                live_targets_set.insert(id.clone());
            }
            for acc in &conn.accounts {
                if let Some(id) = &acc.detail_target_id {
                    live_targets_set.insert(id.clone());
                }
            }
        }
    }
    for rec in local_reconciliation.values() {
        for acc in &rec.accounts {
            if let Some(id) = &acc.detail_target_id {
                live_targets_set.insert(id.clone());
            }
        }
    }
    let mut live_remote_detail_target_ids: Vec<String> = live_targets_set.into_iter().collect();
    live_remote_detail_target_ids.sort();

    ProjectedRemoteTopology {
        coverage_summary,
        coverage_note: PARTIAL_COVERAGE_NOTE.to_owned(),
        coverage,
        remote_machines,
        remote_relationships,
        live_remote_detail_target_ids,
        server_remote_relationships,
        server_related_machines,
        local_reconciliation,
        server_unmatched_notes,
    }
}

/// Formats strictly allowlisted redacted diagnostics for a report-only machine
/// or remote relationship (`#1252`, `#1299`).
pub(crate) fn redacted_diagnostics_for_remote_machine(
    machine_id: &str,
    connection_id: Option<&str>,
    remote_snapshot: &RemoteNetworkTopologySnapshot,
) -> Option<String> {
    let mut matching_conns: Vec<&DisclosedConnection> = Vec::new();
    let mut matching_history: Vec<DisclosedHistoryEvent> = Vec::new();
    let mut any_found = false;
    let mut all_stale = true;
    let mut history_gap = false;

    for report in &remote_snapshot.reports {
        for rel in &report.relationships {
            if rel.peer_fingerprint == machine_id || report.reporter_fingerprint == machine_id {
                any_found = true;
                if !report.stale {
                    all_stale = false;
                }
                if report.history_gap || rel.history_truncated {
                    history_gap = true;
                }
                for conn in &rel.connections {
                    if connection_id.is_none_or(|cid| {
                        cid.ends_with(&conn.connection_id) || cid == conn.connection_id
                    }) {
                        matching_conns.push(conn);
                    }
                }
                for ev in &rel.recent_changes {
                    matching_history.push(ev.clone());
                }
            }
        }
    }

    if !any_found {
        return None;
    }

    Some(format_remote_redacted_diagnostics(
        connection_id.is_some(),
        all_stale,
        history_gap,
        &matching_conns,
        &matching_history,
    ))
}

/// Converts neutral UniFFI remote report & coverage inputs into a
/// [`RemoteNetworkTopologySnapshot`] and revealable-connection set so
/// `NetworkMapProjectorHandle` uses the exact same projection path as live
/// subscriptions.
pub(crate) fn snapshot_from_uniffi_remote_inputs(
    coverage_inputs: Vec<NetworkMapReporterCoverageInput>,
    report_inputs: Vec<NetworkMapRemoteReportInput>,
) -> (
    RemoteNetworkTopologySnapshot,
    HashSet<(String, DisclosedDirection, String, String)>,
) {
    let mut revealable = HashSet::new();
    let coverage = coverage_inputs
        .into_iter()
        .map(|c| ReporterCoverage {
            reporter_fingerprint: c.reporter_id,
            reporter_name: c.reporter_name,
            state: c.state.into(),
            disclosed_relationship_count: c.disclosed_relationship_count,
            stale: c.stale,
            delayed: c.delayed,
            last_progress_age_ms: c.last_progress_age_ms,
            expires_in_ms: None,
        })
        .collect();

    let reports = report_inputs
        .into_iter()
        .map(|r| {
            let reporter_fp = r.reporter_fingerprint.clone();
            let relationships = r
                .relationships
                .into_iter()
                .map(|rel| {
                    let direction: DisclosedDirection = rel.direction.into();
                    let peer_fp = rel.peer_fingerprint.clone();
                    let connections = rel
                        .connections
                        .into_iter()
                        .map(|c| {
                            if c.can_reveal_details {
                                revealable.insert((
                                    reporter_fp.clone(),
                                    direction,
                                    peer_fp.clone(),
                                    c.connection_id.clone(),
                                ));
                            }
                            let latency = match c.primary_latency_ms {
                                Some(ms) => {
                                    Some(shaman_protocol::DisclosedLatencyReading::measured(
                                        ms,
                                        c.primary_latency_age_ms.unwrap_or(0),
                                    ))
                                }
                                None if c.primary_latency_awaiting => Some(
                                    shaman_protocol::DisclosedLatencyReading::awaiting_measurement(
                                    ),
                                ),
                                None => None,
                            };
                            let primary = c.primary_kind.map(|kind| DisclosedPath {
                                path_id: format!("{}-primary", c.connection_id),
                                kind: DisclosedPathKind::from(
                                    shaman_protocol::ServingPathKind::from(kind),
                                ),
                                reporter_leg_carrier: None,
                                peer_leg_carrier: None,
                                latency,
                            });
                            let backups = c
                                .backups
                                .into_iter()
                                .map(|b| DisclosedBackupPath {
                                    path_id: b.path_id,
                                    kind: DisclosedPathKind::from(
                                        shaman_protocol::ServingPathKind::from(b.kind),
                                    ),
                                    reporter_leg_carrier: None,
                                    peer_leg_carrier: None,
                                    state: if b.ready {
                                        DisclosedBackupState::Ready
                                    } else if b.awaiting_validation {
                                        DisclosedBackupState::AwaitingValidation
                                    } else {
                                        DisclosedBackupState::Unavailable
                                    },
                                    latency: b.latency_ms.map(|ms| {
                                        shaman_protocol::DisclosedLatencyReading::measured(
                                            ms,
                                            b.latency_age_ms.unwrap_or(0),
                                        )
                                    }),
                                })
                                .collect();
                            DisclosedConnection {
                                connection_id: c.connection_id,
                                correlation_id: c.correlation_id,
                                state: if c.draining {
                                    DisclosedConnectionState::Draining
                                } else {
                                    DisclosedConnectionState::Active
                                },
                                primary,
                                backups,
                                backup_evidence: if c.backup_evidence_complete {
                                    DisclosedBackupEvidence::Complete
                                } else {
                                    DisclosedBackupEvidence::Incomplete
                                },
                                detail_ref: None,
                            }
                        })
                        .collect();
                    let recent_changes = rel
                        .recent_changes
                        .into_iter()
                        .map(|ev| DisclosedHistoryEvent {
                            event_id: format!("ev-{}", ev.sequence),
                            connection_id: None,
                            transition: shaman_protocol::DisclosedTransitionKind::PathChanged,
                            previous_path: None,
                            path: None,
                            carrier: None,
                            reason: shaman_protocol::DisclosedDiagnosticReason::None,
                            replacement_connection_id: None,
                            repeat_count: 1,
                            elapsed_ms: ev.sequence.saturating_mul(1000),
                        })
                        .collect();
                    shaman_protocol::DisclosedRelationship {
                        direction,
                        peer_fingerprint: peer_fp,
                        peer_name: rel.peer_name,
                        connectivity: rel.connectivity.into(),
                        connections,
                        recent_changes,
                        history_truncated: rel.history_truncated,
                    }
                })
                .collect();
            RemoteTopologyReport {
                reporter_fingerprint: reporter_fp,
                reporter_name: r.reporter_name,
                stale: r.stale,
                delayed: r.delayed,
                last_progress_age_ms: r.last_progress_age_ms,
                relationships,
                history_gap: r.history_gap,
            }
        })
        .collect();

    (
        RemoteNetworkTopologySnapshot {
            server_epoch: 0,
            revision: 1,
            coverage,
            reports,
        },
        revealable,
    )
}

/// Neutral UniFFI address kind for formatting revealed remote details.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapRemoteAddressKind {
    Direct,
    Relay,
    Unknown,
}

/// Neutral UniFFI address provenance for formatting revealed remote details.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapRemoteAddressSource {
    OfferedWay,
    ObservedEndpoint,
    Unknown,
}

/// Neutral UniFFI address entry for formatting revealed remote details.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapRemoteAddressInput {
    pub kind: NetworkMapRemoteAddressKind,
    pub value: String,
    pub source: NetworkMapRemoteAddressSource,
}

/// Neutral UniFFI interface kind for formatting revealed remote details.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapRemoteInterfaceKind {
    Wifi,
    Ethernet,
    Other,
    Unknown,
}

/// Neutral UniFFI interface entry for formatting revealed remote details.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapRemoteInterfaceInput {
    pub interface_name: Option<String>,
    pub kind: NetworkMapRemoteInterfaceKind,
    pub detail: Option<String>,
}

/// Neutral UniFFI observation kind for formatting revealed remote details.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum NetworkMapRemoteObservationKind {
    Tailscale,
    LocalDiscovery,
    TransportDiagnostic,
    Unknown,
}

/// Neutral UniFFI input for formatting an attributed desktop observation in
/// fakes/tests through the exact same Rust core formatter as live reveals.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapRemoteObservationInput {
    pub kind: NetworkMapRemoteObservationKind,
    pub value: String,
}

/// Neutral UniFFI structured detail payload so fakes pass only raw structured
/// fields and Rust owns 100% of formatting and wording.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NetworkMapRemoteDetailInput {
    pub primary_kind: Option<NetworkMapPathKind>,
    pub primary_latency_ms: Option<u64>,
    pub primary_response_age_ms: Option<u64>,
    pub backups: Vec<NetworkMapBackupObservation>,
    pub addresses: Vec<NetworkMapRemoteAddressInput>,
    pub interfaces: Vec<NetworkMapRemoteInterfaceInput>,
    pub observations: Vec<NetworkMapRemoteObservationInput>,
}

/// Formats a remote connection detail reveal response through the single
/// unified Rust formatter used by live on-demand reveals (so Swift never
/// writes domain prose or Tailscale caveats).
#[uniffi::export]
pub fn network_map_format_remote_details(
    status: NetworkMapRemoteDetailStatus,
    reporter_name: String,
    detail: Option<NetworkMapRemoteDetailInput>,
) -> NetworkMapRemoteConnectionDetails {
    let proto_status = match status {
        NetworkMapRemoteDetailStatus::Loaded => RemoteConnectionDetailStatus::Loaded,
        NetworkMapRemoteDetailStatus::ReferenceExpired => {
            RemoteConnectionDetailStatus::ReferenceExpired
        }
        NetworkMapRemoteDetailStatus::AccessRestricted => {
            RemoteConnectionDetailStatus::AccessRestricted
        }
        NetworkMapRemoteDetailStatus::ReporterNeedsUpdate => {
            RemoteConnectionDetailStatus::ReporterNeedsUpdate
        }
        NetworkMapRemoteDetailStatus::LocalNeedsUpdate => {
            RemoteConnectionDetailStatus::LocalNeedsUpdate
        }
        NetworkMapRemoteDetailStatus::NoExistingConnection => {
            RemoteConnectionDetailStatus::NoExistingConnection
        }
        NetworkMapRemoteDetailStatus::Unavailable => RemoteConnectionDetailStatus::Unavailable,
    };
    let disclosed = detail.map(|input| {
        let primary = input.primary_kind.map(|kind| DisclosedPathDetail {
            path_id: "primary".to_owned(),
            kind: DisclosedPathKind::from(ServingPathKind::from(kind)),
            reporter_leg_carrier: None,
            peer_leg_carrier: None,
            last_response_age_ms: input.primary_response_age_ms,
            latency_state: if input.primary_latency_ms.is_some() {
                DisclosedLatencyState::Measured
            } else {
                DisclosedLatencyState::Unavailable
            },
            latency_ms: input.primary_latency_ms,
        });
        let backups = input
            .backups
            .into_iter()
            .map(|b| DisclosedBackupPathDetail {
                path_id: b.path_id,
                kind: DisclosedPathKind::from(ServingPathKind::from(b.kind)),
                reporter_leg_carrier: None,
                peer_leg_carrier: None,
                state: if b.ready {
                    DisclosedBackupState::Ready
                } else if b.awaiting_validation {
                    DisclosedBackupState::AwaitingValidation
                } else {
                    DisclosedBackupState::Unavailable
                },
                last_validation_age_ms: b.last_validation_age_ms,
                latency_state: if b.latency_ms.is_some() {
                    DisclosedLatencyState::Measured
                } else {
                    DisclosedLatencyState::Unavailable
                },
                latency_ms: b.latency_ms,
            })
            .collect();
        let addresses = input
            .addresses
            .into_iter()
            .map(|a| DisclosedAddress {
                kind: match a.kind {
                    NetworkMapRemoteAddressKind::Direct => DisclosedAddressKind::Direct,
                    NetworkMapRemoteAddressKind::Relay => DisclosedAddressKind::Relay,
                    NetworkMapRemoteAddressKind::Unknown => DisclosedAddressKind::Unknown,
                },
                value: a.value,
                source: match a.source {
                    NetworkMapRemoteAddressSource::OfferedWay => DisclosedAddressSource::OfferedWay,
                    NetworkMapRemoteAddressSource::ObservedEndpoint => {
                        DisclosedAddressSource::ObservedEndpoint
                    }
                    NetworkMapRemoteAddressSource::Unknown => DisclosedAddressSource::Unknown,
                },
            })
            .collect();
        let interfaces = input
            .interfaces
            .into_iter()
            .map(|i| DisclosedInterface {
                interface_name: i.interface_name,
                interface_index: None,
                kind: match i.kind {
                    NetworkMapRemoteInterfaceKind::Wifi => DisclosedInterfaceKind::Wifi,
                    NetworkMapRemoteInterfaceKind::Ethernet => DisclosedInterfaceKind::Ethernet,
                    NetworkMapRemoteInterfaceKind::Other => DisclosedInterfaceKind::Other,
                    NetworkMapRemoteInterfaceKind::Unknown => DisclosedInterfaceKind::Unknown,
                },
                detail: i.detail,
            })
            .collect();
        let observations = input
            .observations
            .into_iter()
            .map(|o| DisclosedOptionalObservation {
                kind: match o.kind {
                    NetworkMapRemoteObservationKind::Tailscale => {
                        DisclosedObservationKind::Tailscale
                    }
                    NetworkMapRemoteObservationKind::LocalDiscovery => {
                        DisclosedObservationKind::LocalDiscovery
                    }
                    NetworkMapRemoteObservationKind::TransportDiagnostic => {
                        DisclosedObservationKind::TransportDiagnostic
                    }
                    NetworkMapRemoteObservationKind::Unknown => DisclosedObservationKind::Unknown,
                },
                attribution: String::new(),
                value: o.value,
            })
            .collect();
        DisclosedConnectionDetail {
            reporter_fingerprint: String::new(),
            reporter_name: Some(reporter_name.clone()),
            direction: DisclosedDirection::Outgoing,
            peer_fingerprint: String::new(),
            peer_name: String::new(),
            connection_id: String::new(),
            state: DisclosedConnectionState::Active,
            primary,
            backups,
            backup_evidence: DisclosedBackupEvidence::Complete,
            addresses,
            interfaces,
            observations,
            next_detail_ref: None,
        }
    });
    format_remote_connection_details(proto_status, disclosed, &reporter_name)
}

fn related_machines_for(
    machine_id: &str,
    relationships: &[NetworkMapRemoteRelationship],
) -> Vec<NetworkMapRelatedMachine> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for rel in relationships {
        let (peer_id, peer_name) = if rel.source_id == machine_id {
            (&rel.target_id, &rel.target_name)
        } else {
            (&rel.source_id, &rel.source_name)
        };
        if peer_id != THIS_IPHONE_NODE_ID && seen.insert(peer_id.clone()) {
            out.push(NetworkMapRelatedMachine {
                id: peer_id.clone(),
                name: peer_name.clone(),
            });
        }
    }
    out
}

fn format_remote_badge(index: usize) -> String {
    let letter = char::from(b'A' + (index % 26) as u8);
    let cycle = index / 26;
    if cycle == 0 {
        letter.to_string()
    } else {
        format!("{letter}{cycle}")
    }
}

fn short_fingerprint(fp: &str) -> String {
    if fp.len() > 8 {
        fp[..8].to_owned()
    } else {
        fp.to_owned()
    }
}

fn remote_machine_symbol(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("laptop") || lower.contains("book") {
        "laptopcomputer"
    } else if lower.contains("nas") || lower.contains("storage") || lower.contains("backup") {
        "externaldrive.connected.to.line.below"
    } else if lower.contains("phone") || lower.contains("iphone") {
        "iphone"
    } else if lower.contains("lab") || lower.contains("server") || lower.contains("rack") {
        "server.rack"
    } else {
        "desktopcomputer"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shaman_protocol::{
        BackupEvidence, ConnectionDirection, ConnectionWorkState, DisclosedAddress,
        DisclosedAddressKind, DisclosedAddressSource, DisclosedInterface, DisclosedInterfaceKind,
        DisclosedLatencyReading, DisclosedOptionalObservation, DisclosedRelationship, PathInstance,
        PathLatencyReading, PathLossReading, ServingPathKind,
    };

    fn local_conn(
        id: &str,
        peer_fp: &str,
        corr: Option<&str>,
        kind: ServingPathKind,
    ) -> LiveConnectionRecord {
        LiveConnectionRecord {
            connection_id: id.to_owned(),
            correlation_id: corr.map(str::to_owned),
            direction: ConnectionDirection::Outgoing,
            peer_fingerprint: peer_fp.to_owned(),
            remote_alias: None,
            peer_id: None,
            primary: Some(PathInstance {
                path_id: format!("{id}-p"),
                kind,
                this_device_carrier: None,
                remote_carrier: None,
                last_response_age_ms: Some(1000),
                latency: PathLatencyReading::Measured {
                    smoothed_ms: 12,
                    sample_age_ms: 500,
                },
                loss: PathLossReading::Unavailable,
                traffic_counters: None,
                tailscale_match: None,
            }),
            backups: Vec::new(),
            backup_evidence: BackupEvidence::Complete,
            work_state: ConnectionWorkState::Idle,
            subscriptions: Vec::new(),
            missing_evidence: Vec::new(),
        }
    }

    #[test]
    fn coverage_counts_only_distinct_paired_servers_and_explains_gaps_without_version_jargon() {
        let paired = vec![
            ("fp-studio".to_owned(), "Studio".to_owned()),
            ("fp-homelab".to_owned(), "homelab".to_owned()),
            ("fp-scratch".to_owned(), "scratch".to_owned()),
        ];
        let snap = RemoteNetworkTopologySnapshot {
            server_epoch: 1,
            revision: 1,
            coverage: vec![
                ReporterCoverage {
                    reporter_fingerprint: "fp-studio".to_owned(),
                    reporter_name: "Studio".to_owned(),
                    state: ReporterCoverageState::Reporting,
                    disclosed_relationship_count: 1,
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: Some(2000),
                    expires_in_ms: None,
                },
                ReporterCoverage {
                    reporter_fingerprint: "fp-homelab".to_owned(),
                    reporter_name: "homelab".to_owned(),
                    state: ReporterCoverageState::ReporterNeedsUpdate,
                    disclosed_relationship_count: 0,
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: None,
                    expires_in_ms: None,
                },
                ReporterCoverage {
                    reporter_fingerprint: "fp-scratch".to_owned(),
                    reporter_name: "scratch".to_owned(),
                    state: ReporterCoverageState::AccessRestricted,
                    disclosed_relationship_count: 0,
                    stale: false,
                    delayed: false,
                    last_progress_age_ms: None,
                    expires_in_ms: None,
                },
            ],
            reports: vec![RemoteTopologyReport {
                reporter_fingerprint: "fp-studio".to_owned(),
                reporter_name: "Studio".to_owned(),
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(2000),
                history_gap: false,
                relationships: vec![DisclosedRelationship {
                    direction: DisclosedDirection::Outgoing,
                    peer_fingerprint: "fp-nas".to_owned(),
                    peer_name: "NAS".to_owned(),
                    connectivity: DisclosedConnectivity::Connected,
                    connections: Vec::new(),
                    recent_changes: Vec::new(),
                    history_truncated: false,
                }],
            }],
        };

        let projected =
            project_remote_topology("fp-phone", &paired, &HashMap::new(), &snap, |_, _, _, _| {
                false
            });

        assert_eq!(projected.coverage_summary, "1 of 3 servers reporting");
        assert_eq!(projected.coverage.len(), 3);
        let homelab = projected
            .coverage
            .iter()
            .find(|c| c.reporter_name == "homelab")
            .expect("homelab coverage");
        assert!(homelab.status_label.contains("homelab"));
        assert!(!homelab.status_label.to_lowercase().contains("version"));
        assert!(!homelab.status_label.to_lowercase().contains("floor"));

        assert_eq!(projected.remote_machines.len(), 1);
        assert_eq!(projected.remote_machines[0].name, "NAS");
        assert_eq!(projected.remote_machines[0].badge, "Discovered");
    }

    #[test]
    fn correlates_local_and_remote_by_correlation_id_and_retains_disagreement_with_ages() {
        let paired = vec![("fp-studio".to_owned(), "Studio".to_owned())];
        let local = local_conn(
            "c-local-1",
            "fp-studio",
            Some("corr-abc"),
            ServingPathKind::DirectQuic,
        );
        let mut local_by_fp: HashMap<&str, Vec<&LiveConnectionRecord>> = HashMap::new();
        local_by_fp.insert("fp-studio", vec![&local]);

        let snap = RemoteNetworkTopologySnapshot {
            server_epoch: 1,
            revision: 2,
            coverage: vec![ReporterCoverage {
                reporter_fingerprint: "fp-studio".to_owned(),
                reporter_name: "Studio".to_owned(),
                state: ReporterCoverageState::Reporting,
                disclosed_relationship_count: 1,
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(4000),
                expires_in_ms: None,
            }],
            reports: vec![RemoteTopologyReport {
                reporter_fingerprint: "fp-studio".to_owned(),
                reporter_name: "Studio".to_owned(),
                stale: false,
                delayed: false,
                last_progress_age_ms: Some(4000),
                history_gap: false,
                relationships: vec![DisclosedRelationship {
                    direction: DisclosedDirection::Incoming,
                    peer_fingerprint: "fp-phone".to_owned(),
                    peer_name: "This iPhone".to_owned(),
                    connectivity: DisclosedConnectivity::Connected,
                    connections: vec![DisclosedConnection {
                        connection_id: "c-remote-1".to_owned(),
                        correlation_id: Some("corr-abc".to_owned()),
                        state: DisclosedConnectionState::Active,
                        primary: Some(DisclosedPath {
                            path_id: "p-r".to_owned(),
                            kind: DisclosedPathKind::RelayQuic,
                            reporter_leg_carrier: None,
                            peer_leg_carrier: None,
                            latency: Some(DisclosedLatencyReading::measured(45, 2000)),
                        }),
                        backups: Vec::new(),
                        backup_evidence: DisclosedBackupEvidence::Complete,
                        detail_ref: None,
                    }],
                    recent_changes: Vec::new(),
                    history_truncated: false,
                }],
            }],
        };

        let projected =
            project_remote_topology("fp-phone", &paired, &local_by_fp, &snap, |_, _, _, _| true);

        let rec = projected
            .local_reconciliation
            .get(&("fp-studio".to_owned(), "c-local-1".to_owned()))
            .expect("matched reconciliation");
        assert_eq!(rec.badge.as_deref(), Some("Reports differ"));
        assert!(rec.summary.as_deref().unwrap().contains("This iPhone"));
        assert!(rec.summary.as_deref().unwrap().contains("Studio"));
        assert!(
            rec.note
                .as_deref()
                .unwrap()
                .contains("this machine's observation")
        );
        assert_eq!(rec.accounts.len(), 2);
        assert!(rec.accounts[0].is_local);
        assert!(!rec.accounts[1].is_local);
        assert!(rec.accounts[1].can_reveal_details);
    }

    #[test]
    fn desktop_tailscale_observation_is_attributed_and_keeps_flow_carriage_unknown() {
        let detail = DisclosedConnectionDetail {
            reporter_fingerprint: "fp-studio".to_owned(),
            reporter_name: Some("Studio".to_owned()),
            direction: DisclosedDirection::Outgoing,
            peer_fingerprint: "fp-nas".to_owned(),
            peer_name: "NAS".to_owned(),
            connection_id: "c1".to_owned(),
            state: DisclosedConnectionState::Active,
            primary: None,
            backups: Vec::new(),
            backup_evidence: DisclosedBackupEvidence::Complete,
            addresses: vec![DisclosedAddress {
                kind: DisclosedAddressKind::Direct,
                value: "192.168.1.40:51820".to_owned(),
                source: DisclosedAddressSource::ObservedEndpoint,
            }],
            interfaces: vec![DisclosedInterface {
                interface_name: Some("en0".to_owned()),
                interface_index: Some(4),
                kind: DisclosedInterfaceKind::Wifi,
                detail: None,
            }],
            observations: vec![DisclosedOptionalObservation {
                kind: DisclosedObservationKind::Tailscale,
                attribution: "Reported by Studio".to_owned(),
                value: "Tailscale peer online".to_owned(),
            }],
            next_detail_ref: None,
        };

        let formatted = format_remote_connection_details(
            RemoteConnectionDetailStatus::Loaded,
            Some(detail),
            "Studio",
        );
        assert_eq!(formatted.status, NetworkMapRemoteDetailStatus::Loaded);
        assert_eq!(formatted.observations.len(), 1);
        let ts = &formatted.observations[0];
        assert_eq!(ts.kind_label, "Tailscale observation");
        assert_eq!(ts.attribution, "Reported by Studio");
        assert!(
            ts.flow_carriage_note
                .as_deref()
                .unwrap()
                .contains("Exact flow carriage is unknown")
        );

        let expired = format_remote_connection_details(
            RemoteConnectionDetailStatus::ReferenceExpired,
            None,
            "Studio",
        );
        assert_eq!(
            expired.status,
            NetworkMapRemoteDetailStatus::ReferenceExpired
        );
        assert!(expired.status_note.is_some());
        assert!(
            !expired
                .status_note
                .as_deref()
                .unwrap()
                .to_lowercase()
                .contains("version")
        );
    }

    #[test]
    fn stale_report_withdraws_live_claims_without_declaring_disconnection() {
        let paired = vec![("fp-studio".to_owned(), "Studio".to_owned())];
        let snap = RemoteNetworkTopologySnapshot {
            server_epoch: 1,
            revision: 3,
            coverage: vec![ReporterCoverage {
                reporter_fingerprint: "fp-studio".to_owned(),
                reporter_name: "Studio".to_owned(),
                state: ReporterCoverageState::Stale,
                disclosed_relationship_count: 1,
                stale: true,
                delayed: false,
                last_progress_age_ms: Some(35_000),
                expires_in_ms: Some(25_000),
            }],
            reports: vec![RemoteTopologyReport {
                reporter_fingerprint: "fp-studio".to_owned(),
                reporter_name: "Studio".to_owned(),
                stale: true,
                delayed: false,
                last_progress_age_ms: Some(35_000),
                history_gap: true,
                relationships: vec![DisclosedRelationship {
                    direction: DisclosedDirection::Outgoing,
                    peer_fingerprint: "fp-nas".to_owned(),
                    peer_name: "NAS".to_owned(),
                    connectivity: DisclosedConnectivity::Connected,
                    connections: Vec::new(),
                    recent_changes: Vec::new(),
                    history_truncated: false,
                }],
            }],
        };

        let projected =
            project_remote_topology("fp-phone", &paired, &HashMap::new(), &snap, |_, _, _, _| {
                true
            });
        assert_eq!(projected.coverage_summary, "0 of 1 server reporting");
        assert!(projected.coverage[0].stale);
        assert!(
            projected.coverage[0]
                .stale_note
                .as_deref()
                .unwrap()
                .contains("does not prove remote machines disconnected")
        );
        assert_eq!(projected.remote_relationships.len(), 1);
        assert!(projected.remote_relationships[0].stale);
        assert!(projected.remote_relationships[0].connections.is_empty());
    }
}
