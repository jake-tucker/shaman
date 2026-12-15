//! Public-safe release size and relay load baseline schemas, comparison math,
//! Spec #1168 growth-budget enforcement, and publication privacy checks
//! (Issue #1169).
//!
//! All baseline files contain allowlisted, anonymous fields only: no real
//! machine names, usernames, personal paths, private IP addresses, real
//! fingerprints, credentials, or secrets.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Schema version for size and load baseline snapshots.
pub const BASELINE_SCHEMA_VERSION: u32 = 1;

/// Spec #1168 cumulative growth targets in bytes (MiB = 1,048,576 bytes).
pub const MIB: u64 = 1024 * 1024;
pub const BUDGET_SHAMAN_STRIPPED_BYTES: u64 = 5 * MIB;
pub const BUDGET_RELAY_STRIPPED_BYTES: u64 = 2 * MIB;
pub const BUDGET_IOS_ARCHIVE_BYTES: u64 = 5 * MIB;
pub const BUDGET_IOS_EXECUTABLE_BYTES: u64 = 3 * MIB;

/// Spec #1168 relay load regression budgets.
pub const BUDGET_RELAY_MEMORY_GROWTH_PCT: f64 = 20.0;
pub const BUDGET_RELAY_BYTE_THROUGHPUT_REGRESSION_PCT: f64 = 10.0;

/// Separate byte measurements for the four release artifacts required by Spec #1168.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReleaseArtifactSizes {
    /// Stripped `shaman` server/CLI executable (`--profile dist`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shaman_stripped_bytes: Option<u64>,
    /// Stripped `shaman-relay` executable (`--profile dist`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shaman_relay_stripped_bytes: Option<u64>,
    /// Size-optimised iOS Rust static library (`libshaman_thin_client.a`, `--profile size`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ios_rust_archive_bytes: Option<u64>,
    /// Release-linked iOS app executable (`Shaman.app/Shaman`, `Release`, `generic/platform=iOS`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ios_linked_executable_bytes: Option<u64>,
}

/// Summary of duplicate crate versions from `cargo tree --duplicates`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct DuplicateDependencyAudit {
    pub duplicate_crate_families: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub families: Vec<String>,
}

/// Allowlisted, public-safe release binary size snapshot.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SizeBaselineSnapshot {
    pub schema_version: u32,
    pub phase: String,
    pub revision: String,
    pub toolchain: String,
    pub target: String,
    pub profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ios_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ios_core_profile: Option<String>,
    pub environment_category: String,
    pub recorded_date_utc: String,
    pub artifacts: ReleaseArtifactSizes,
    #[serde(default)]
    pub duplicate_dependencies: DuplicateDependencyAudit,
}

/// One row of a like-for-like size comparison.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ArtifactSizeDelta {
    pub artifact: String,
    pub baseline_bytes: Option<u64>,
    pub candidate_bytes: Option<u64>,
    pub delta_bytes: Option<i64>,
    pub delta_mib: Option<f64>,
    pub budget_bytes: u64,
    pub budget_mib: f64,
    /// `Some(true)` if measured on both and within budget; `Some(false)` if
    /// over budget OR present in baseline but missing in candidate; `None` only
    /// when absent in the baseline.
    pub within_budget: Option<bool>,
    pub missing_in_candidate: bool,
}

/// Full comparison between two [`SizeBaselineSnapshot`] files.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct SizeComparisonReport {
    pub target: String,
    pub profile: String,
    pub environment_category: String,
    pub baseline_revision: String,
    pub candidate_revision: String,
    pub baseline_phase: String,
    pub candidate_phase: String,
    pub rows: Vec<ArtifactSizeDelta>,
    pub missing_artifacts: Vec<String>,
    pub duplicate_families_delta: i64,
    pub all_within_budget: bool,
}

/// Compares two release size snapshots, enforcing like-for-like target,
/// profile, environment category, and iOS build configuration, and treating any
/// artifact measured in `baseline` that is missing in `candidate` as a failure.
pub fn compare_size_baselines(
    baseline: &SizeBaselineSnapshot,
    candidate: &SizeBaselineSnapshot,
) -> Result<SizeComparisonReport, String> {
    if baseline.target != candidate.target {
        return Err(format!(
            "cannot compare different targets: baseline `{}` vs candidate `{}` (like-for-like required)",
            baseline.target, candidate.target
        ));
    }
    if baseline.profile != candidate.profile {
        return Err(format!(
            "cannot compare different profiles: baseline `{}` vs candidate `{}` (like-for-like required)",
            baseline.profile, candidate.profile
        ));
    }
    if baseline.environment_category != candidate.environment_category {
        return Err(format!(
            "cannot compare different environments: baseline `{}` vs candidate `{}` (like-for-like required)",
            baseline.environment_category, candidate.environment_category
        ));
    }
    if baseline.ios_target.is_some() && baseline.ios_target != candidate.ios_target {
        return Err(format!(
            "cannot compare different iOS targets: baseline `{:?}` vs candidate `{:?}` (like-for-like required)",
            baseline.ios_target, candidate.ios_target
        ));
    }
    if baseline.ios_core_profile.is_some()
        && baseline.ios_core_profile != candidate.ios_core_profile
    {
        return Err(format!(
            "cannot compare different iOS core profiles: baseline `{:?}` vs candidate `{:?}` (like-for-like required)",
            baseline.ios_core_profile, candidate.ios_core_profile
        ));
    }

    let row = |artifact: &str, base: Option<u64>, cand: Option<u64>, budget: u64| {
        let (delta_bytes, delta_mib, within_budget, missing_in_candidate) = match (base, cand) {
            (Some(b), Some(c)) => {
                let delta = c as i64 - b as i64;
                let within = delta <= budget as i64;
                (
                    Some(delta),
                    Some(round3(delta as f64 / MIB as f64)),
                    Some(within),
                    false,
                )
            }
            (Some(_), None) => (None, None, Some(false), true),
            (None, _) => (None, None, None, false),
        };
        ArtifactSizeDelta {
            artifact: artifact.to_owned(),
            baseline_bytes: base,
            candidate_bytes: cand,
            delta_bytes,
            delta_mib,
            budget_bytes: budget,
            budget_mib: round3(budget as f64 / MIB as f64),
            within_budget,
            missing_in_candidate,
        }
    };
    let rows = vec![
        row(
            "shaman (stripped)",
            baseline.artifacts.shaman_stripped_bytes,
            candidate.artifacts.shaman_stripped_bytes,
            BUDGET_SHAMAN_STRIPPED_BYTES,
        ),
        row(
            "shaman-relay (stripped)",
            baseline.artifacts.shaman_relay_stripped_bytes,
            candidate.artifacts.shaman_relay_stripped_bytes,
            BUDGET_RELAY_STRIPPED_BYTES,
        ),
        row(
            "libshaman_thin_client.a (iOS Rust archive)",
            baseline.artifacts.ios_rust_archive_bytes,
            candidate.artifacts.ios_rust_archive_bytes,
            BUDGET_IOS_ARCHIVE_BYTES,
        ),
        row(
            "Shaman.app/Shaman (linked iOS executable)",
            baseline.artifacts.ios_linked_executable_bytes,
            candidate.artifacts.ios_linked_executable_bytes,
            BUDGET_IOS_EXECUTABLE_BYTES,
        ),
    ];
    let missing_artifacts: Vec<String> = rows
        .iter()
        .filter(|r| r.missing_in_candidate)
        .map(|r| r.artifact.clone())
        .collect();
    let has_any_compared = rows.iter().any(|r| r.within_budget.is_some());
    let all_within_budget = has_any_compared
        && missing_artifacts.is_empty()
        && rows
            .iter()
            .filter_map(|r| r.within_budget)
            .all(|within| within);
    let duplicate_families_delta = candidate.duplicate_dependencies.duplicate_crate_families as i64
        - baseline.duplicate_dependencies.duplicate_crate_families as i64;

    Ok(SizeComparisonReport {
        target: candidate.target.clone(),
        profile: candidate.profile.clone(),
        environment_category: candidate.environment_category.clone(),
        baseline_revision: baseline.revision.clone(),
        candidate_revision: candidate.revision.clone(),
        baseline_phase: baseline.phase.clone(),
        candidate_phase: candidate.phase.clone(),
        rows,
        missing_artifacts,
        duplicate_families_delta,
        all_within_budget,
    })
}

/// Formats a [`SizeComparisonReport`] as a public-safe Markdown table.
pub fn render_size_comparison_markdown(report: &SizeComparisonReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "### Release size comparison (`{}`, `{}` profile, `{}`)\n\n",
        report.target, report.profile, report.environment_category
    ));
    out.push_str(&format!(
        "- Baseline: `{}` ({})\n- Candidate: `{}` ({})\n- Duplicate crate families delta: `{:+}`\n\n",
        short_rev(&report.baseline_revision),
        report.baseline_phase,
        short_rev(&report.candidate_revision),
        report.candidate_phase,
        report.duplicate_families_delta,
    ));
    out.push_str(
        "| Artifact | Baseline (bytes / MiB) | Candidate (bytes / MiB) | Delta (bytes / MiB) | Target budget | Status |\n",
    );
    out.push_str("| --- | ---: | ---: | ---: | ---: | --- |\n");
    for row in &report.rows {
        let base_str = fmt_bytes_opt(row.baseline_bytes);
        let cand_str = fmt_bytes_opt(row.candidate_bytes);
        let delta_str = match (row.delta_bytes, row.delta_mib) {
            (Some(b), Some(m)) => format!("{b:+} B ({m:+.3} MiB)"),
            _ => "n/a".to_owned(),
        };
        let status = if row.missing_in_candidate {
            "MISSING IN CANDIDATE"
        } else {
            match row.within_budget {
                Some(true) => "within budget",
                Some(false) => "OVER BUDGET",
                None => "not measured in baseline",
            }
        };
        out.push_str(&format!(
            "| {} | {} | {} | {} | +{:.1} MiB | {} |\n",
            row.artifact, base_str, cand_str, delta_str, row.budget_mib, status
        ));
    }
    out
}

/// Allowlisted, public-safe sustained relay load rehearsal snapshot.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RelayLoadBaselineSnapshot {
    pub schema_version: u32,
    pub phase: String,
    pub revision: String,
    pub toolchain: String,
    pub relay_protocol: String,
    pub environment_category: String,
    pub scope: String,
    pub recorded_date_utc: String,
    pub configured_max_connections: u32,
    pub configured_joins_per_account: u32,
    pub serving_machines: usize,
    pub active_joins: usize,
    pub iterations: usize,
    pub payload_bytes_per_iteration: u64,
    pub payload_bytes_total: u64,
    /// Median (p50) sustained bidirectional throughput across `iterations`.
    pub byte_throughput_mib_per_sec: f64,
    pub byte_throughput_min_mib_per_sec: f64,
    pub byte_throughput_max_mib_per_sec: f64,
    pub join_latency_p50_ms: f64,
    pub join_latency_p95_ms: f64,
    pub join_latency_p99_ms: f64,
    pub join_latency_worst_ms: f64,
    pub rss_before_bytes: Option<u64>,
    pub rss_active_bytes: Option<u64>,
    pub rss_delta_bytes: Option<i64>,
    pub rss_bytes_per_active_join: Option<f64>,
    pub process_peak_rss_bytes: Option<u64>,
    pub cpu_user_ms: f64,
    pub cpu_system_ms: f64,
    pub open_fds_peak: Option<u64>,
    pub relay_verifications_succeeded: u64,
    pub relay_verifications_shed: u64,
    pub endpoint_signatures: u64,
    pub join_failures: usize,
}

/// Comparison of two [`RelayLoadBaselineSnapshot`] runs against Spec #1168 targets.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RelayLoadComparisonReport {
    pub baseline_revision: String,
    pub candidate_revision: String,
    pub environment_category: String,
    pub baseline_relay_protocol: String,
    pub candidate_relay_protocol: String,
    pub active_joins: usize,
    pub iterations: usize,
    pub payload_bytes_total: u64,
    pub baseline_throughput_mib_per_sec: f64,
    pub candidate_throughput_mib_per_sec: f64,
    pub throughput_change_pct: f64,
    pub throughput_within_budget: bool,
    pub baseline_rss_bytes_per_join: Option<f64>,
    pub candidate_rss_bytes_per_join: Option<f64>,
    pub memory_change_pct: Option<f64>,
    pub memory_within_budget: bool,
    pub memory_missing: bool,
    pub all_within_budget: bool,
}

/// Compares two relay load snapshots like-for-like across environment, scope,
/// join count, serving machines, iteration count, and payload volume.
///
/// Cross-protocol comparisons (such as comparing Phase 3's `unstable-3` against
/// the pre-Phase 1 `unstable-2` baseline) are intentionally permitted and both
/// protocol labels are reported in the output. Missing memory telemetry fails
/// the comparison instead of passing silently.
pub fn compare_relay_load_baselines(
    baseline: &RelayLoadBaselineSnapshot,
    candidate: &RelayLoadBaselineSnapshot,
) -> Result<RelayLoadComparisonReport, String> {
    if baseline.environment_category != candidate.environment_category {
        return Err(format!(
            "cannot compare relay load from different environments: baseline `{}` vs candidate `{}`",
            baseline.environment_category, candidate.environment_category
        ));
    }
    if baseline.scope != candidate.scope {
        return Err(format!(
            "cannot compare relay load across different scopes: baseline `{}` vs candidate `{}`",
            baseline.scope, candidate.scope
        ));
    }
    if baseline.active_joins != candidate.active_joins {
        return Err(format!(
            "cannot compare relay load with different active_joins: baseline {} vs candidate {}",
            baseline.active_joins, candidate.active_joins
        ));
    }
    if baseline.serving_machines != candidate.serving_machines {
        return Err(format!(
            "cannot compare relay load with different serving_machines: baseline {} vs candidate {}",
            baseline.serving_machines, candidate.serving_machines
        ));
    }
    if baseline.iterations != candidate.iterations
        || baseline.payload_bytes_per_iteration != candidate.payload_bytes_per_iteration
    {
        return Err(format!(
            "cannot compare relay load with different workload parameters: baseline {}x{}B vs candidate {}x{}B",
            baseline.iterations,
            baseline.payload_bytes_per_iteration,
            candidate.iterations,
            candidate.payload_bytes_per_iteration
        ));
    }
    if baseline.byte_throughput_mib_per_sec <= 0.0 {
        return Err("baseline byte_throughput_mib_per_sec must be positive".to_owned());
    }
    if candidate.join_failures > 0 {
        return Err(format!(
            "candidate relay load run had {} join failure(s); expected 0",
            candidate.join_failures
        ));
    }

    let throughput_change_pct = round2(
        ((candidate.byte_throughput_mib_per_sec - baseline.byte_throughput_mib_per_sec)
            / baseline.byte_throughput_mib_per_sec)
            * 100.0,
    );
    let throughput_within_budget =
        throughput_change_pct >= -BUDGET_RELAY_BYTE_THROUGHPUT_REGRESSION_PCT;

    let (memory_change_pct, memory_within_budget, memory_missing) = match (
        baseline.rss_bytes_per_active_join,
        candidate.rss_bytes_per_active_join,
    ) {
        (Some(base_mem), Some(cand_mem)) if base_mem > 0.0 && cand_mem > 0.0 => {
            let pct = round2(((cand_mem - base_mem) / base_mem) * 100.0);
            (Some(pct), pct <= BUDGET_RELAY_MEMORY_GROWTH_PCT, false)
        }
        _ => (None, false, true),
    };
    let all_within_budget = throughput_within_budget && memory_within_budget && !memory_missing;

    Ok(RelayLoadComparisonReport {
        baseline_revision: baseline.revision.clone(),
        candidate_revision: candidate.revision.clone(),
        environment_category: candidate.environment_category.clone(),
        baseline_relay_protocol: baseline.relay_protocol.clone(),
        candidate_relay_protocol: candidate.relay_protocol.clone(),
        active_joins: candidate.active_joins,
        iterations: candidate.iterations,
        payload_bytes_total: candidate.payload_bytes_total,
        baseline_throughput_mib_per_sec: baseline.byte_throughput_mib_per_sec,
        candidate_throughput_mib_per_sec: candidate.byte_throughput_mib_per_sec,
        throughput_change_pct,
        throughput_within_budget,
        baseline_rss_bytes_per_join: baseline.rss_bytes_per_active_join,
        candidate_rss_bytes_per_join: candidate.rss_bytes_per_active_join,
        memory_change_pct,
        memory_within_budget,
        memory_missing,
        all_within_budget,
    })
}

/// Formats a [`RelayLoadComparisonReport`] as a public-safe Markdown table.
pub fn render_relay_load_comparison_markdown(report: &RelayLoadComparisonReport) -> String {
    let mut out = String::new();
    let proto_label = if report.baseline_relay_protocol == report.candidate_relay_protocol {
        format!("`{}`", report.baseline_relay_protocol)
    } else {
        format!(
            "`{}` -> `{}`",
            report.baseline_relay_protocol, report.candidate_relay_protocol
        )
    };
    out.push_str(&format!(
        "### Relay load comparison ({} active joins, {} iterations, {proto_label}, `{}`)\n\n",
        report.active_joins, report.iterations, report.environment_category
    ));
    out.push_str(&format!(
        "- Baseline: `{}` (`{}`)\n- Candidate: `{}` (`{}`)\n\n",
        short_rev(&report.baseline_revision),
        report.baseline_relay_protocol,
        short_rev(&report.candidate_revision),
        report.candidate_relay_protocol,
    ));
    out.push_str("| Metric | Baseline | Candidate | Change | Target budget | Status |\n");
    out.push_str("| --- | ---: | ---: | ---: | ---: | --- |\n");
    out.push_str(&format!(
        "| Byte throughput (median) | {:.2} MiB/s | {:.2} MiB/s | {:+.2}% | >= -{:.0}% | {} |\n",
        report.baseline_throughput_mib_per_sec,
        report.candidate_throughput_mib_per_sec,
        report.throughput_change_pct,
        BUDGET_RELAY_BYTE_THROUGHPUT_REGRESSION_PCT,
        if report.throughput_within_budget {
            "within budget"
        } else {
            "REGRESSION"
        }
    ));
    let (base_mem, cand_mem, delta_mem, mem_status) = if report.memory_missing {
        (
            report.baseline_rss_bytes_per_join.map_or_else(
                || "missing".to_owned(),
                |b| format!("{:.1} KiB/join", b / 1024.0),
            ),
            report.candidate_rss_bytes_per_join.map_or_else(
                || "missing".to_owned(),
                |c| format!("{:.1} KiB/join", c / 1024.0),
            ),
            "n/a".to_owned(),
            "MISSING MEMORY DATA",
        )
    } else {
        (
            format!(
                "{:.1} KiB/join",
                report.baseline_rss_bytes_per_join.unwrap_or(0.0) / 1024.0
            ),
            format!(
                "{:.1} KiB/join",
                report.candidate_rss_bytes_per_join.unwrap_or(0.0) / 1024.0
            ),
            format!("{:+.2}%", report.memory_change_pct.unwrap_or(0.0)),
            if report.memory_within_budget {
                "within budget"
            } else {
                "OVER BUDGET"
            },
        )
    };
    out.push_str(&format!(
        "| Memory per active join | {base_mem} | {cand_mem} | {delta_mem} | <= +{:.0}% | {mem_status} |\n",
        BUDGET_RELAY_MEMORY_GROWTH_PCT
    ));
    out
}

/// A potential privacy or secret leak detected in a public-safe report or JSON artifact.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublicSafetyFinding {
    pub line: usize,
    pub category: &'static str,
    pub detail: String,
}

impl fmt::Display for PublicSafetyFinding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "line {} [{}]: {}",
            self.line, self.category, self.detail
        )
    }
}

/// Scans text intended for publication under `docs/validation/` for personal
/// paths, private credentials, real invites, and private-key headers.
///
/// Synthetic fixtures explicitly marked with `synthetic-fixture` or RFC 5737
/// documentation addresses (`192.0.2.0/24`, `198.51.100.0/24`, `203.0.113.0/24`,
/// `2001:db8::/32`) and `.example`/`.example.com` domains are permitted.
pub fn scan_public_safe_text(content: &str) -> Vec<PublicSafetyFinding> {
    let mut findings = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        // Personal home directory paths across macOS, Linux, and Windows.
        if contains_personal_path(line) {
            findings.push(PublicSafetyFinding {
                line: line_no,
                category: "personal_path",
                detail: "contains a user home directory path; replace with a placeholder"
                    .to_owned(),
            });
        }
        // Private keys or bearer tokens.
        if line.contains("BEGIN PRIVATE KEY")
            || line.contains("BEGIN EC PRIVATE KEY")
            || line.contains("BEGIN RSA PRIVATE KEY")
            || line.contains("ghp_")
            || line.contains("github_pat_")
            || line.contains("Authorization: Bearer ")
                && !line.contains("<token>")
                && !line.contains("<TOKEN>")
        {
            findings.push(PublicSafetyFinding {
                line: line_no,
                category: "credential",
                detail: "contains private key or credential material".to_owned(),
            });
        }
        // Real invite strings outside lines clearly marked as synthetic fixtures.
        if line.contains("shaman-v2-")
            && !line.contains("shaman-v2-<")
            && !line.contains("synthetic")
            && !line.contains("SYNTHETIC")
            && !line.contains("CEIRCEIR")
            && !line.contains("TTLFK3N4")
            && !line.contains("GMZTGMZT")
        {
            findings.push(PublicSafetyFinding {
                line: line_no,
                category: "invite_token",
                detail: "contains a non-placeholder shaman-v2- invite string".to_owned(),
            });
        }
    }
    findings
}

fn contains_personal_path(line: &str) -> bool {
    for prefix in ["/Users/", "/home/", "C:\\Users\\", "C:/Users/"] {
        if let Some(pos) = line.find(prefix) {
            let after = &line[pos + prefix.len()..];
            // Placeholders like `/Users/<user>` are allowed.
            if !after.starts_with('<') {
                return true;
            }
        }
    }
    false
}

fn fmt_bytes_opt(bytes: Option<u64>) -> String {
    match bytes {
        Some(b) => format!("{b} B ({:.3} MiB)", b as f64 / MIB as f64),
        None => "n/a".to_owned(),
    }
}

fn short_rev(rev: &str) -> &str {
    rev.get(..12).unwrap_or(rev)
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}
