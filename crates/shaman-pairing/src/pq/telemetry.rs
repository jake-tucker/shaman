//! Secret-free workload instrumentation for one-machine and distributed
//! post-quantum serving, reconnect, and relay recovery benchmarks and CI
//! stress checks (Spec #1130 "Capacity" & "Acceptance and release",
//! Decisions #1124 & #1129, Issue #1145).
//!
//! # Separation Invariant
//!
//! Relay proof verification metrics ([`RelayVerificationReport`]) are always
//! captured and reported separately from per-endpoint signing metrics
//! ([`EndpointSigningReport`]) so distributed relay verification capacity is
//! never conflated with a single machine's hardware or software signing
//! throughput.
//!
//! # Secret-Free Invariant
//!
//! No type or log emitter in this module accepts or records private keys,
//! seeds, invite tokens, challenge nonces, signatures, or peer payload bytes.

use std::time::Duration;

use shaman_identity::{ClassMetricsSnapshot, SignMetricsSnapshot};

use super::admission::ServingAdmissionMetricsSnapshot;
use crate::reconnect::ReconnectMetricsSnapshot;

/// Deterministic distribution summary over a set of elapsed durations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LatencySummary {
    pub samples: usize,
    pub min: Duration,
    pub p50: Duration,
    pub p95: Duration,
    pub p99: Duration,
    pub max: Duration,
    pub mean: Duration,
}

impl LatencySummary {
    /// Computes exact nearest-rank p50/p95/p99, min, max, and mean over
    /// `durations` deterministically (independent of input ordering).
    pub fn from_samples(durations: &[Duration]) -> Self {
        if durations.is_empty() {
            return Self::default();
        }
        let mut sorted = durations.to_vec();
        sorted.sort_unstable();
        let n = sorted.len();
        let sum_nanos: u128 = sorted.iter().map(Duration::as_nanos).sum();
        let mean_nanos = sum_nanos / (n as u128);
        let mean = Duration::new(
            (mean_nanos / 1_000_000_000) as u64,
            (mean_nanos % 1_000_000_000) as u32,
        );
        Self {
            samples: n,
            min: sorted[0],
            p50: nearest_rank(&sorted, 50),
            p95: nearest_rank(&sorted, 95),
            p99: nearest_rank(&sorted, 99),
            max: sorted[n - 1],
            mean,
        }
    }
}

fn nearest_rank(sorted: &[Duration], percentile: usize) -> Duration {
    debug_assert!(!sorted.is_empty());
    let n = sorted.len();
    let idx = (percentile * n).div_ceil(100).saturating_sub(1).min(n - 1);
    sorted[idx]
}

/// Endpoint-local signing metrics for one machine (serving server, peer, or
/// phone), separated by [`shaman_identity::SignOrigin`] class (`local` vs
/// `inbound`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EndpointSigningReport {
    /// Logical non-secret role label (e.g. `"serving-1"`, `"client-burst"`, `"phone"`).
    pub endpoint_role: String,
    pub local: ClassMetricsSnapshot,
    pub inbound: ClassMetricsSnapshot,
    pub busy_retries: u64,
    pub reopens: u64,
    pub late_results_discarded: u64,
    pub peak_active_jobs: usize,
    pub peak_waiting: usize,
    pub spawned_workers: usize,
    pub max_workers: usize,
    pub queue_delay_max: Duration,
    pub execution_duration_max: Duration,
}

impl EndpointSigningReport {
    pub fn from_snapshot(endpoint_role: impl Into<String>, snapshot: SignMetricsSnapshot) -> Self {
        Self {
            endpoint_role: endpoint_role.into(),
            local: snapshot.local,
            inbound: snapshot.inbound,
            busy_retries: snapshot.busy_retries,
            reopens: snapshot.reopens,
            late_results_discarded: snapshot.late_results_discarded,
            peak_active_jobs: snapshot.peak_active_jobs,
            peak_waiting: snapshot.peak_waiting,
            spawned_workers: snapshot.spawned_workers,
            max_workers: snapshot.max_workers,
            queue_delay_max: snapshot.queue_delay_max(),
            execution_duration_max: snapshot.execution_duration_max,
        }
    }
}

/// Relay-side CPU proof verification and relay capacity metrics, explicitly
/// separated from endpoint signing throughput (Spec #1130, Decision #1124).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RelayVerificationReport {
    pub max_concurrent_verifications: usize,
    pub max_waiting_verifications: usize,
    pub verifications_submitted: u64,
    pub verifications_succeeded: u64,
    pub verifications_invalid_proof: u64,
    pub verifications_shed: u64,
    pub verifications_timed_out: u64,
    pub verifications_cancelled: u64,
    pub peak_active_verifications: usize,
    pub peak_waiting_verifications: usize,
    pub verification_queue_delay_max: Duration,
    pub verification_duration_max: Duration,
    pub handshakes_at_once: usize,
    pub connections_at_once: u32,
    pub joined_connections_per_account: u32,
    pub pending_joins_per_destination: usize,
    pub connections_shed: u64,
    pub joins_succeeded: u64,
    pub joins_busy_destination: u64,
    pub joins_account_capped: u64,
    pub joins_not_waiting: u64,
    pub joins_timed_out: u64,
    pub peak_active_joins: usize,
}

/// Secret-free summary of a single-machine serving/reconnect workload (such as
/// 1 direct LAN, 10 direct LAN, 10 carried to one server, or 64 stress to one
/// server).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OneMachineWorkloadReport {
    pub workload_name: String,
    pub serving_admission: ServingAdmissionMetricsSnapshot,
    pub serving_signing: EndpointSigningReport,
    pub client_signing: Vec<EndpointSigningReport>,
    pub reconnect: ReconnectMetricsSnapshot,
    /// Present only when the workload traversed a relay; strictly separated
    /// from `serving_signing` and `client_signing`.
    pub relay_verification: Option<RelayVerificationReport>,
    pub completion_latency: LatencySummary,
    pub recovery_duration: Option<Duration>,
    pub established_traffic_succeeded: u64,
    pub established_traffic_failed: u64,
    pub trust_records_intact: bool,
}

impl OneMachineWorkloadReport {
    /// Emits a structured, secret-free `tracing::info!` summary of the
    /// one-machine workload separating serving admission, endpoint signing,
    /// reconnect coalescing/backoff, and relay verification.
    pub fn emit_tracing_summary(&self) {
        tracing::info!(
            workload = %self.workload_name,
            serving_peak_handshakes = self.serving_admission.peak_active_handshakes,
            serving_established = self.serving_admission.total_established(),
            serving_shed = self.serving_admission.total_shed(),
            serving_timed_out = self.serving_admission.total_timed_out(),
            serving_refused_auth = self.serving_admission.total_refused_auth(),
            server_flight_bytes_max = self.serving_admission.server_flight_bytes_max,
            client_flight_bytes_max = self.serving_admission.client_flight_bytes_max,
            signing_local_succeeded = self.serving_signing.local.succeeded,
            signing_inbound_succeeded = self.serving_signing.inbound.succeeded,
            signing_inbound_queue_full = self.serving_signing.inbound.queue_full,
            signing_inbound_evicted = self.serving_signing.inbound.evicted_for_local,
            signing_peak_waiting = self.serving_signing.peak_waiting,
            reconnect_started = self.reconnect.attempts_started,
            reconnect_coalesced = self.reconnect.attempts_coalesced,
            reconnect_backoff_waits = self.reconnect.backoff_waits,
            reconnect_explicit_bypasses = self.reconnect.explicit_retry_bypasses,
            relay_verifications_succeeded = self
                .relay_verification
                .map_or(0, |r| r.verifications_succeeded),
            relay_verifications_shed = self
                .relay_verification
                .map_or(0, |r| r.verifications_shed),
            relay_verifications_invalid = self
                .relay_verification
                .map_or(0, |r| r.verifications_invalid_proof),
            established_traffic_ok = self.established_traffic_succeeded,
            established_traffic_failed = self.established_traffic_failed,
            trust_intact = self.trust_records_intact,
            "pq one-machine workload summary"
        );
    }
}

/// Secret-free summary of a distributed multi-machine, multi-account relay
/// workload (such as 64 or 256 distributed carried reconnects), strictly
/// separating relay CPU verification from every serving/client endpoint's
/// signing work.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DistributedWorkloadReport {
    pub workload_name: String,
    pub account_count: usize,
    pub serving_machines: Vec<(ServingAdmissionMetricsSnapshot, EndpointSigningReport)>,
    pub client_signing: Vec<EndpointSigningReport>,
    pub reconnect: ReconnectMetricsSnapshot,
    /// Central relay proof verification & capacity metrics, never folded into
    /// endpoint signing counters.
    pub relay_verification: RelayVerificationReport,
    pub completion_latency: LatencySummary,
    pub recovery_duration: Option<Duration>,
    pub trust_records_intact: bool,
}

impl DistributedWorkloadReport {
    /// Total signatures produced across all serving endpoints (separate from
    /// relay verification).
    pub fn total_serving_signatures(&self) -> u64 {
        self.serving_machines
            .iter()
            .map(|(_, s)| s.local.succeeded + s.inbound.succeeded)
            .sum()
    }

    /// Total signatures produced across all client endpoints (separate from
    /// relay verification).
    pub fn total_client_signatures(&self) -> u64 {
        self.client_signing
            .iter()
            .map(|s| s.local.succeeded + s.inbound.succeeded)
            .sum()
    }

    /// Emits a structured, secret-free `tracing::info!` summary of the
    /// distributed workload.
    pub fn emit_tracing_summary(&self) {
        tracing::info!(
            workload = %self.workload_name,
            accounts = self.account_count,
            serving_machines = self.serving_machines.len(),
            total_serving_signatures = self.total_serving_signatures(),
            total_client_signatures = self.total_client_signatures(),
            relay_verifications_submitted = self.relay_verification.verifications_submitted,
            relay_verifications_succeeded = self.relay_verification.verifications_succeeded,
            relay_verifications_invalid = self.relay_verification.verifications_invalid_proof,
            relay_verifications_shed = self.relay_verification.verifications_shed,
            relay_peak_active_verifications = self.relay_verification.peak_active_verifications,
            relay_peak_waiting_verifications = self.relay_verification.peak_waiting_verifications,
            relay_joins_succeeded = self.relay_verification.joins_succeeded,
            relay_joins_busy_destination = self.relay_verification.joins_busy_destination,
            relay_joins_account_capped = self.relay_verification.joins_account_capped,
            completion_samples = self.completion_latency.samples,
            completion_p95_ms = self.completion_latency.p95.as_millis() as u64,
            completion_max_ms = self.completion_latency.max.as_millis() as u64,
            trust_intact = self.trust_records_intact,
            "pq distributed workload summary"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_summary_computes_deterministic_percentiles() {
        let samples: Vec<Duration> = (1..=100).rev().map(Duration::from_millis).collect();
        let summary = LatencySummary::from_samples(&samples);
        assert_eq!(summary.samples, 100);
        assert_eq!(summary.min, Duration::from_millis(1));
        assert_eq!(summary.p50, Duration::from_millis(50));
        assert_eq!(summary.p95, Duration::from_millis(95));
        assert_eq!(summary.p99, Duration::from_millis(99));
        assert_eq!(summary.max, Duration::from_millis(100));
        assert_eq!(summary.mean, Duration::from_micros(50_500));
    }
}
