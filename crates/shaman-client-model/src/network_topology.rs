//! Model-owned display words and status roles for authorised remote network
//! topology discovery and source coverage (Spec #1276 Phase 3, #1249, #1250,
//! #1295).
//!
//! All user-facing copy uses ordinary English sentence case and never mentions
//! "version" or "floor" (ADR-0078).

use shaman_protocol::{
    DisclosedConnection, DisclosedConnectivity, DisclosedDirection, DisclosedHistoryEvent,
    DisclosedLatencyReading, ReporterCoverage, ReporterCoverageState,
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
    }
}
