//! Secret-free post-quantum workload collection and stress benchmark harness
//! (Issue #1147, Spec #1130 "Capacity" & "Acceptance and release", Decisions
//! #1124 and #1129).
//!
//! Runs all four ordinary workloads (default: 100 simultaneous-start
//! repetitions each, zero failed reconnects required, timing from first attempt
//! through the last usable connection including retries) plus both stress
//! workloads (64 reconnects to one serving machine and 256 distributed relayed
//! reconnects) with genuine PQ mTLS 1.3 (`X25519MLKEM768`) and `unstable-2`
//! relay proofs, strictly separating relay proof verification from endpoint
//! signing and recording all required timing and resource metrics.
//!
//! IMPORTANT: Loopback runs of this harness are **rehearsal / sizing evidence
//! only** and NEVER substitute for physical hardware release validation across
//! Apple silicon macOS 26+, iPhone, Windows 11 physical TPM 2.0, and Linux
//! physical TPM 2.0 (`docs/validation/0987-hardware-identity.md`).
//!
//! Examples:
//! ```sh
//! # Full 100-repetition ordinary + 64/256 stress rehearsal (software-87):
//! cargo run --release --locked --example pq_workload_harness -- --workload all --reps 100
//!
//! # Fast smoke rehearsal across all four canonical strategies:
//! cargo run --release --locked --example pq_workload_harness -- --workload all --strategy all --reps 5
//!
//! # Emit JSON for pasting into validation records:
//! cargo run --release --locked --example pq_workload_harness -- --workload all --reps 100 --json
//! ```

use std::{
    collections::HashSet,
    net::{Ipv4Addr, SocketAddr},
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use clap::{Parser, ValueEnum};
use futures_util::future::join_all;
use rustls::pki_types::ServerName;
use serde::Serialize;
use shaman_identity::{
    AttemptGuard, CanonicalIdentity, Fingerprint, HardwareSigningJob, IdentityKind, IdentitySigner,
    JobFailure, ScheduledSigner, SignContext, Signer, SigningSchedulerConfig, SoftwareSigningJob,
    testing::deterministic_signer,
};
use shaman_pairing::{
    MULTIPLEXED, SERVING_IDENTITY_NAME,
    pq::{
        ClientEligibility, LatencySummary, PqServingMultiplexer, RELAY_TAKE_UPS_AT_ONCE,
        SERVING_HANDSHAKES_AT_ONCE, ServingAdmissionMetricsSnapshot, ServingHandshakeAdmission,
        pq_client_config, pq_server_config, pq_tls_connect_with_context,
    },
    reconnect::JitteredBackoff,
    relay::v2::{PqDialer, PqRelayPresence, PqRelayPresenceConfig, Stop},
};
use shaman_relay::{
    Admission, AdmissionRule, Identity as RelayIdentity, RelayConfig, RelayWorkloadMetricsSnapshot,
    RunningRelay, ScriptedProvider,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Barrier,
    task::JoinHandle,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const DEFAULT_ORDINARY_REPS: usize = 100;
const ECHO_PAYLOAD: [u8; 16] = *b"shaman-pq-bench!";

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum WorkloadSelection {
    /// Run all 4 ordinary workloads + both 64 and 256 stress workloads.
    All,
    /// 1 direct PQ mTLS reconnect (provisional p95 < 500 ms).
    OneDirectLan,
    /// 10 simultaneous direct PQ mTLS reconnects to 1 server (provisional p95 < 2 s).
    TenDirectLan,
    /// 10 simultaneous carried (`unstable-2` relay) reconnects to 1 server (provisional p95 < 5 s).
    TenCarriedOneServer,
    /// 64 simultaneous distributed carried reconnects across servers & accounts (provisional p95 < 5 s).
    SixtyFourDistributedCarried,
    /// Stress: 64 simultaneous direct reconnects to 1 server + live established traffic + recovery.
    Stress64OneServer,
    /// Stress: 256 simultaneous distributed carried reconnects across servers & accounts + recovery.
    Stress256Distributed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum StrategySelection {
    /// Software ML-DSA-87 (`0x03`, `0x0906`).
    Software87,
    /// Hardware ML-DSA-87 (`0x01`, `0x0906`) — simulated with software keys in loopback harness.
    Hardware87,
    /// Hardware ML-DSA-65 (`0x01`, `0x0905`) — simulated with software keys in loopback harness.
    Hardware65,
    /// Hybrid P-256 + ML-DSA-65 (`0x02`, `0xFE01`) — simulated with software keys in loopback harness.
    Hybrid,
    /// Sweep all four canonical strategies.
    All,
}

impl StrategySelection {
    fn kinds(self) -> Vec<IdentityKind> {
        match self {
            Self::Software87 => vec![IdentityKind::SoftwareMlDsa87],
            Self::Hardware87 => vec![IdentityKind::HardwareMlDsa87],
            Self::Hardware65 => vec![IdentityKind::HardwareMlDsa65],
            Self::Hybrid => vec![IdentityKind::HybridMlDsa65EcdsaP256Sha512],
            Self::All => IdentityKind::ALL.to_vec(),
        }
    }
}

fn kind_label(kind: IdentityKind) -> &'static str {
    match kind {
        IdentityKind::HardwareMlDsa87 => "hardware-ml-dsa-87",
        IdentityKind::HardwareMlDsa65 => "hardware-ml-dsa-65",
        IdentityKind::HybridMlDsa65EcdsaP256Sha512 => "hybrid-p256-ml-dsa-65",
        IdentityKind::SoftwareMlDsa87 => "software-ml-dsa-87",
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "pq_workload_harness",
    about = "Post-quantum reconnect workload collection and 64/256 stress benchmark harness"
)]
struct Cli {
    #[arg(long, value_enum, default_value_t = WorkloadSelection::All)]
    workload: WorkloadSelection,
    #[arg(long, value_enum, default_value_t = StrategySelection::Software87)]
    strategy: StrategySelection,
    /// Simultaneous-start repetitions for each ordinary workload (protocol default: 100).
    #[arg(long, default_value_t = DEFAULT_ORDINARY_REPS)]
    reps: usize,
    /// Number of repetitions for stress workloads (default: 1).
    #[arg(long, default_value_t = 1)]
    stress_reps: usize,
    /// Override relay concurrent proof verification limit (default: relay default 64).
    #[arg(long)]
    relay_verifications_at_once: Option<u32>,
    /// Override relay bounded proof verification queue size (default: relay default 64).
    #[arg(long)]
    relay_verification_queue: Option<usize>,
    /// Emit structured JSON report on stdout.
    #[arg(long)]
    json: bool,
    /// Allow ordinary workloads with failed reconnects to exit 0 (default: fail on any ordinary failure).
    #[arg(long)]
    allow_ordinary_failures: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
struct LatencyMetricsJson {
    samples: usize,
    min_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    worst_ms: f64,
    mean_ms: f64,
}

impl From<LatencySummary> for LatencyMetricsJson {
    fn from(s: LatencySummary) -> Self {
        let to_ms = |d: Duration| d.as_secs_f64() * 1_000.0;
        Self {
            samples: s.samples,
            min_ms: round3(to_ms(s.min)),
            p50_ms: round3(to_ms(s.p50)),
            p95_ms: round3(to_ms(s.p95)),
            p99_ms: round3(to_ms(s.p99)),
            worst_ms: round3(to_ms(s.max)),
            mean_ms: round3(to_ms(s.mean)),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
struct AdmissionJson {
    peak_active_handshakes: usize,
    established: u64,
    shed: u64,
    timed_out: u64,
    refused_auth: u64,
    cancelled: u64,
    server_flight_bytes_max: u64,
    client_flight_bytes_max: u64,
}

impl From<&ServingAdmissionMetricsSnapshot> for AdmissionJson {
    fn from(a: &ServingAdmissionMetricsSnapshot) -> Self {
        Self {
            peak_active_handshakes: a.peak_active_handshakes,
            established: a.total_established(),
            shed: a.total_shed(),
            timed_out: a.total_timed_out(),
            refused_auth: a.total_refused_auth(),
            cancelled: a.direct.cancelled + a.wsl.cancelled + a.relay.cancelled + a.quic.cancelled,
            server_flight_bytes_max: a.server_flight_bytes_max,
            client_flight_bytes_max: a.client_flight_bytes_max,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
struct SigningAggregateJson {
    endpoints: usize,
    local_succeeded: u64,
    inbound_succeeded: u64,
    queue_full: u64,
    evicted_for_local: u64,
    timed_out: u64,
    cancelled: u64,
    busy_retries: u64,
    reopens: u64,
    late_results_discarded: u64,
    peak_active_jobs_max: usize,
    peak_waiting_max: usize,
    spawned_workers_total: usize,
    queue_delay_max_ms: f64,
    execution_duration_max_ms: f64,
}

impl SigningAggregateJson {
    fn from_schedulers(schedulers: &[Arc<ScheduledSigner>]) -> Self {
        let mut agg = Self {
            endpoints: schedulers.len(),
            ..Self::default()
        };
        let mut max_queue_delay = Duration::ZERO;
        let mut max_exec = Duration::ZERO;
        for sched in schedulers {
            let s = sched.metrics_snapshot();
            agg.local_succeeded += s.local.succeeded;
            agg.inbound_succeeded += s.inbound.succeeded;
            agg.queue_full += s.local.queue_full + s.inbound.queue_full;
            agg.evicted_for_local += s.inbound.evicted_for_local;
            agg.timed_out += s.local.timed_out + s.inbound.timed_out;
            agg.cancelled += s.local.cancelled + s.inbound.cancelled;
            agg.busy_retries += s.busy_retries;
            agg.reopens += s.reopens;
            agg.late_results_discarded += s.late_results_discarded;
            agg.peak_active_jobs_max = agg.peak_active_jobs_max.max(s.peak_active_jobs);
            agg.peak_waiting_max = agg.peak_waiting_max.max(s.peak_waiting);
            agg.spawned_workers_total += s.spawned_workers;
            max_queue_delay = max_queue_delay.max(s.queue_delay_max());
            max_exec = max_exec.max(s.execution_duration_max);
        }
        agg.queue_delay_max_ms = round3(max_queue_delay.as_secs_f64() * 1_000.0);
        agg.execution_duration_max_ms = round3(max_exec.as_secs_f64() * 1_000.0);
        agg
    }
}

#[derive(Clone, Debug, Default, Serialize)]
struct RelayVerificationJson {
    max_concurrent_verifications: usize,
    max_waiting_verifications: usize,
    verifications_submitted: u64,
    verifications_succeeded: u64,
    verifications_invalid_proof: u64,
    verifications_shed: u64,
    verifications_timed_out: u64,
    verifications_cancelled: u64,
    peak_active_verifications: usize,
    peak_waiting_verifications: usize,
    verification_queue_delay_max_ms: f64,
    verification_duration_max_ms: f64,
    connections_shed: u64,
    joins_succeeded: u64,
    joins_busy_destination: u64,
    joins_account_capped: u64,
    joins_not_waiting: u64,
    joins_timed_out: u64,
    peak_active_joins: usize,
}

impl From<RelayWorkloadMetricsSnapshot> for RelayVerificationJson {
    fn from(snap: RelayWorkloadMetricsSnapshot) -> Self {
        Self {
            max_concurrent_verifications: snap.verification.max_concurrent,
            max_waiting_verifications: snap.verification.max_waiting,
            verifications_submitted: snap.verification.submitted,
            verifications_succeeded: snap.verification.succeeded,
            verifications_invalid_proof: snap.verification.invalid_proof,
            verifications_shed: snap.verification.shed,
            verifications_timed_out: snap.verification.timed_out,
            verifications_cancelled: snap.verification.cancelled,
            peak_active_verifications: snap.verification.peak_active,
            peak_waiting_verifications: snap.verification.peak_waiting,
            verification_queue_delay_max_ms: round3(
                snap.verification.queue_delay_max.as_secs_f64() * 1_000.0,
            ),
            verification_duration_max_ms: round3(
                snap.verification.verify_duration_max.as_secs_f64() * 1_000.0,
            ),
            connections_shed: snap.connections_shed,
            joins_succeeded: snap.joins_succeeded,
            joins_busy_destination: snap.joins_busy_destination,
            joins_account_capped: snap.joins_account_capped,
            joins_not_waiting: snap.joins_not_waiting,
            joins_timed_out: snap.joins_timed_out,
            peak_active_joins: snap.peak_active_joins,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
struct ResourceMetricsJson {
    user_cpu_ms: f64,
    system_cpu_ms: f64,
    rss_before_bytes: Option<u64>,
    rss_after_bytes: Option<u64>,
    /// Process-wide high-water mark (`ru_maxrss` on Unix); invoke single workloads
    /// in separate processes when measuring isolated per-workload peak RSS.
    process_peak_rss_bytes: Option<u64>,
    threads_before: Option<usize>,
    threads_after: Option<usize>,
    open_fds_before: Option<usize>,
    open_fds_after: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
struct WorkloadResultJson {
    workload: String,
    category: &'static str,
    strategy: String,
    repetitions: usize,
    burst_size: usize,
    serving_machines: usize,
    accounts: usize,
    expected_reconnects: u64,
    succeeded_reconnects: u64,
    failed_reconnects: u64,
    retries: u64,
    burst_completion_latency: LatencyMetricsJson,
    individual_connection_latency: LatencyMetricsJson,
    provisional_p95_target_ms: Option<f64>,
    provisional_p95_met: Option<bool>,
    serving_admission: AdmissionJson,
    serving_signing: SigningAggregateJson,
    client_signing: SigningAggregateJson,
    relay_verification: Option<RelayVerificationJson>,
    established_traffic_succeeded: u64,
    established_traffic_failed: u64,
    recovery_duration_ms: Option<f64>,
    trust_records_intact: bool,
    resources: ResourceMetricsJson,
}

#[derive(Debug, Serialize)]
struct SuiteReportJson {
    environment_kind: &'static str,
    sign_off_status: &'static str,
    os: String,
    arch: String,
    cpu_cores: usize,
    ordinary_repetitions: usize,
    stress_repetitions: usize,
    results: Vec<WorkloadResultJson>,
}

fn round3(v: f64) -> f64 {
    (v * 1_000.0).round() / 1_000.0
}

// ---------------------------------------------------------------------------
// Cross-platform process resource measurement (CPU, RSS, threads, FDs/handles)
// ---------------------------------------------------------------------------

struct ProcessSample {
    user_cpu: Duration,
    system_cpu: Duration,
    rss_bytes: Option<u64>,
    peak_rss_bytes: Option<u64>,
    threads: Option<usize>,
    open_fds: Option<usize>,
}

impl ProcessSample {
    fn capture() -> Self {
        let (user_cpu, system_cpu, rusage_peak_rss) = capture_cpu_and_peak_rss();
        let rss_bytes = capture_current_rss();
        let peak_rss_bytes = match (rusage_peak_rss, rss_bytes) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        Self {
            user_cpu,
            system_cpu,
            rss_bytes,
            peak_rss_bytes,
            threads: capture_thread_count(),
            open_fds: capture_open_fd_count(),
        }
    }

    fn delta(before: &Self, after: &Self) -> ResourceMetricsJson {
        let user = after.user_cpu.saturating_sub(before.user_cpu);
        let sys = after.system_cpu.saturating_sub(before.system_cpu);
        ResourceMetricsJson {
            user_cpu_ms: round3(user.as_secs_f64() * 1_000.0),
            system_cpu_ms: round3(sys.as_secs_f64() * 1_000.0),
            rss_before_bytes: before.rss_bytes,
            rss_after_bytes: after.rss_bytes,
            process_peak_rss_bytes: after.peak_rss_bytes.or(before.peak_rss_bytes),
            threads_before: before.threads,
            threads_after: after.threads,
            open_fds_before: before.open_fds,
            open_fds_after: after.open_fds,
        }
    }
}

fn capture_current_rss() -> Option<u64> {
    let pid = sysinfo::Pid::from_u32(std::process::id());
    let mut system = sysinfo::System::new().ok()?;
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).map(sysinfo::Process::memory)
}

#[cfg(unix)]
fn capture_cpu_and_peak_rss() -> (Duration, Duration, Option<u64>) {
    // SAFETY: zero-initialized `libc::rusage` passed to `getrusage(RUSAGE_SELF)`.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    if rc != 0 {
        return (Duration::ZERO, Duration::ZERO, None);
    }
    let tv_to_dur = |tv: libc::timeval| -> Duration {
        let secs = u64::try_from(tv.tv_sec).unwrap_or(0);
        let micros = u32::try_from(tv.tv_usec).unwrap_or(0);
        Duration::new(secs, micros.saturating_mul(1_000))
    };
    let maxrss_raw = u64::try_from(usage.ru_maxrss).ok();
    #[cfg(target_os = "macos")]
    let peak_bytes = maxrss_raw;
    #[cfg(not(target_os = "macos"))]
    let peak_bytes = maxrss_raw.map(|kib| kib.saturating_mul(1024));
    (
        tv_to_dur(usage.ru_utime),
        tv_to_dur(usage.ru_stime),
        peak_bytes,
    )
}

#[cfg(windows)]
fn capture_cpu_and_peak_rss() -> (Duration, Duration, Option<u64>) {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetProcessTimes},
    };
    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut kernel = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut user = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: valid out pointers to `GetProcessTimes` for the current process.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return (Duration::ZERO, Duration::ZERO, None);
    }
    let ft_to_dur = |ft: FILETIME| -> Duration {
        let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
        Duration::from_nanos(ticks.saturating_mul(100))
    };
    (ft_to_dur(user), ft_to_dur(kernel), None)
}

#[cfg(target_os = "linux")]
fn capture_open_fd_count() -> Option<usize> {
    std::fs::read_dir("/proc/self/fd").ok().map(Iterator::count)
}

#[cfg(target_os = "macos")]
fn capture_open_fd_count() -> Option<usize> {
    std::fs::read_dir("/dev/fd").ok().map(Iterator::count)
}

#[cfg(windows)]
fn capture_open_fd_count() -> Option<usize> {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut count: u32 = 0;
    // SAFETY: valid out pointer for current process handle count.
    let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
    (ok != 0).then_some(count as usize)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn capture_open_fd_count() -> Option<usize> {
    None
}

#[cfg(target_os = "linux")]
fn capture_thread_count() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Threads:") {
            return rest.trim().parse().ok();
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn capture_thread_count() -> Option<usize> {
    let out = std::process::Command::new("ps")
        .args(["-M", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let lines = text.lines().count();
    lines.checked_sub(1)
}

#[cfg(windows)]
fn capture_thread_count() -> Option<usize> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
    };
    let pid = std::process::id();
    // SAFETY: snapshot handle closed before return; `dwSize` initialized.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut count = 0usize;
        if Thread32First(snap, &mut entry) != 0 {
            loop {
                if entry.th32OwnerProcessID == pid {
                    count += 1;
                }
                if Thread32Next(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        Some(count)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn capture_thread_count() -> Option<usize> {
    None
}

// ---------------------------------------------------------------------------
// Eligibility & signers
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct EnrolledSet {
    pins: HashSet<Fingerprint>,
}

impl EnrolledSet {
    fn new(pins: impl IntoIterator<Item = Fingerprint>) -> Self {
        Self {
            pins: pins.into_iter().collect(),
        }
    }

    fn count(&self) -> usize {
        self.pins.len()
    }
}

impl ClientEligibility for EnrolledSet {
    fn is_eligible(
        &self,
        identity: &CanonicalIdentity,
        _enrollment_token: Option<&shaman_pairing::invite_v2::InviteToken>,
    ) -> bool {
        self.pins.contains(&identity.fingerprint())
    }
}

struct DeterministicJob(IdentitySigner);

impl SoftwareSigningJob for DeterministicJob {
    fn sign_attempt(&self, message: &[u8], guard: &AttemptGuard) -> Result<Vec<u8>, JobFailure> {
        guard.check()?;
        self.0.sign(message).map_err(JobFailure::from)
    }
}

impl HardwareSigningJob for DeterministicJob {
    fn sign_attempt(
        &mut self,
        message: &[u8],
        guard: &AttemptGuard,
    ) -> Result<Vec<u8>, JobFailure> {
        guard.check()?;
        self.0.sign(message).map_err(JobFailure::from)
    }

    fn reopen(&mut self) -> Result<(), JobFailure> {
        Ok(())
    }
}

fn scheduled_signer(
    kind: IdentityKind,
    seed: [u8; 32],
    workers: usize,
) -> (IdentitySigner, Arc<ScheduledSigner>) {
    let inner = deterministic_signer(kind, seed);
    let identity = inner.identity().clone();
    let cfg = SigningSchedulerConfig::default().with_software_workers(workers.max(1));
    let sched = match kind {
        IdentityKind::SoftwareMlDsa87 => Arc::new(ScheduledSigner::new_software_job(
            identity,
            Arc::new(DeterministicJob(inner)),
            cfg,
        )),
        IdentityKind::HardwareMlDsa87
        | IdentityKind::HardwareMlDsa65
        | IdentityKind::HybridMlDsa65EcdsaP256Sha512 => Arc::new(
            ScheduledSigner::try_spawn_hardware(
                move || Ok::<_, std::io::Error>((identity, DeterministicJob(inner))),
                cfg,
                |err| err,
            )
            .expect("spawn hardware signing thread"),
        ),
    };
    let signer = IdentitySigner::from_arc(Arc::clone(&sched) as Arc<dyn Signer>);
    (signer, sched)
}

fn seed_for(tag: u8, idx: usize) -> [u8; 32] {
    let mut seed = [0u8; 32];
    seed[0] = tag;
    seed[1..9].copy_from_slice(&(idx as u64).to_be_bytes());
    seed
}

fn aggregate_admissions(admissions: &[ServingHandshakeAdmission]) -> AdmissionJson {
    let mut out = AdmissionJson::default();
    for adm in admissions {
        let s = adm.metrics_snapshot();
        out.peak_active_handshakes = out.peak_active_handshakes.max(s.peak_active_handshakes);
        out.established += s.total_established();
        out.shed += s.total_shed();
        out.timed_out += s.total_timed_out();
        out.refused_auth += s.total_refused_auth();
        out.cancelled +=
            s.direct.cancelled + s.wsl.cancelled + s.relay.cancelled + s.quic.cancelled;
        out.server_flight_bytes_max = out.server_flight_bytes_max.max(s.server_flight_bytes_max);
        out.client_flight_bytes_max = out.client_flight_bytes_max.max(s.client_flight_bytes_max);
    }
    out
}

// ---------------------------------------------------------------------------
// Direct server & carried relay infrastructure
// ---------------------------------------------------------------------------

struct DirectBenchServer {
    addr: SocketAddr,
    signer: IdentitySigner,
    scheduler: Arc<ScheduledSigner>,
    admission: ServingHandshakeAdmission,
    eligibility: Arc<EnrolledSet>,
    task: JoinHandle<()>,
}

impl DirectBenchServer {
    async fn start(kind: IdentityKind, client_pins: Vec<Fingerprint>) -> Result<Self> {
        let workers = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(4)
            .min(8);
        let (signer, scheduler) = scheduled_signer(kind, seed_for(0x10, 1), workers);
        let eligibility = Arc::new(EnrolledSet::new(client_pins));
        let direct_tls = pq_server_config(
            &signer,
            eligibility.clone(),
            vec![MULTIPLEXED.to_vec()],
            false,
        )?;
        let carried_tls = pq_server_config(
            &signer,
            eligibility.clone(),
            vec![MULTIPLEXED.to_vec()],
            true,
        )?;
        let admission = ServingHandshakeAdmission::default();
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await?;
        let addr = listener.local_addr()?;
        let mut mux = PqServingMultiplexer::start(
            admission.clone(),
            TlsAcceptor::from(direct_tls.config),
            TlsAcceptor::from(carried_tls.config),
            256,
        );
        mux.attach_tcp_listener(listener, None);
        let task = tokio::spawn(async move {
            while let Some(mut conn) = mux.next_established().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    loop {
                        match conn.stream.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if conn.stream.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                                if conn.stream.flush().await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
            }
            mux.shutdown();
        });
        Ok(Self {
            addr,
            signer,
            scheduler,
            admission,
            eligibility,
            task,
        })
    }

    fn shutdown(self) {
        self.admission.shutdown();
        self.task.abort();
    }
}

async fn start_relay(
    dir: &tempfile::TempDir,
    verifications_at_once: Option<u32>,
    verification_queue: Option<usize>,
) -> Result<(RunningRelay, String, Arc<ScriptedProvider>)> {
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("github"));
    let admission = Admission::by([provider.clone() as Arc<dyn AdmissionRule>]);
    let probe = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await?;
    let addr = probe.local_addr()?;
    drop(probe);
    let public_address = format!("http://{addr}");
    let mut cfg = RelayConfig::new(addr, dir.path().join("relay.db"), public_address.clone())
        .with_connection_log(std::io::sink())
        .with_admission(admission)
        .with_greeting_timeout(Duration::from_secs(10))
        .with_join_timeout(Duration::from_secs(10));
    if let Some(cap) = verifications_at_once {
        cfg = cfg.with_verifications_at_once(
            NonZeroU32::new(cap).context("relay_verifications_at_once must be > 0")?,
        );
    }
    if let Some(q) = verification_queue {
        cfg = cfg.with_verification_queue_capacity(q);
    }
    let relay = shaman_relay::start(cfg, provider.clone()).await?;
    Ok((relay, public_address, provider))
}

async fn log_in_v2(
    dialer: &PqDialer,
    relay_addr: &str,
    provider: &ScriptedProvider,
    subject: &str,
    user: &str,
    signer: &IdentitySigner,
    label: &str,
) -> Result<()> {
    let (mut conv, _) = dialer
        .open(relay_addr, signer, Duration::from_secs(10))
        .await
        .map_err(|err| anyhow::anyhow!("open relay for login ({label}): {err:?}"))?;
    conv.say(&shaman_relay_protocol::v2::ServerMessage::BeginLogin {
        hostname: label.to_owned(),
    })
    .await
    .map_err(|err| anyhow::anyhow!("BeginLogin ({label}): {err:?}"))?;
    let shaman_relay_protocol::v2::RelayMessage::LoginStarted { user_code, .. } = conv
        .hear()
        .await
        .context("relay closed before LoginStarted")?
    else {
        bail!("expected LoginStarted for {label}");
    };
    if !provider.approve(
        &user_code,
        RelayIdentity {
            subject: subject.to_owned(),
            username: user.to_owned(),
        },
    ) {
        bail!("scripted provider rejected approval for {label}");
    }
    match conv.hear().await {
        Some(shaman_relay_protocol::v2::RelayMessage::LoginDone { .. }) => {}
        other => bail!("expected LoginDone for {label}, got {other:?}"),
    }
    conv.close().await;
    Ok(())
}

async fn direct_reconnect_once(
    addr: SocketAddr,
    server_pin: Fingerprint,
    client_signer: &IdentitySigner,
    retry_seed: u64,
    max_attempts: usize,
) -> Result<(Duration, u64)> {
    let start = Instant::now();
    let mut backoff = JitteredBackoff::with_seed(
        Duration::from_millis(5),
        Duration::from_millis(80),
        retry_seed,
    );
    let mut retries = 0u64;
    for attempt in 0..max_attempts {
        if attempt > 0 {
            retries += 1;
            tokio::time::sleep(backoff.next()).await;
        }
        let Ok(tcp) = TcpStream::connect(addr).await else {
            continue;
        };
        let Ok(client_tls) =
            pq_client_config(server_pin, client_signer, None, vec![MULTIPLEXED.to_vec()])
        else {
            continue;
        };
        let connector = TlsConnector::from(client_tls.config);
        let server_name = ServerName::try_from(SERVING_IDENTITY_NAME).expect("valid server name");
        let Ok(mut tls) =
            pq_tls_connect_with_context(&connector, server_name, tcp, SignContext::local()).await
        else {
            continue;
        };
        if tls.write_all(&ECHO_PAYLOAD).await.is_err() || tls.flush().await.is_err() {
            continue;
        }
        let mut echo = [0u8; ECHO_PAYLOAD.len()];
        if tls.read_exact(&mut echo).await.is_ok() && echo == ECHO_PAYLOAD {
            let _ = tls.shutdown().await;
            return Ok((start.elapsed(), retries));
        }
    }
    bail!("direct reconnect failed after {max_attempts} attempts")
}

async fn carried_reconnect_once(
    dialer: &PqDialer,
    relay_addr: &str,
    server_pin: Fingerprint,
    client_signer: &IdentitySigner,
    stop: Arc<Stop>,
    retry_seed: u64,
    max_attempts: usize,
) -> Result<(Duration, u64)> {
    let start = Instant::now();
    let mut backoff = JitteredBackoff::with_seed(
        Duration::from_millis(10),
        Duration::from_millis(120),
        retry_seed,
    );
    let mut retries = 0u64;
    for attempt in 0..max_attempts {
        if attempt > 0 {
            retries += 1;
            tokio::time::sleep(backoff.next()).await;
        }
        let Ok(carried) = dialer
            .join(
                relay_addr,
                client_signer,
                server_pin,
                Duration::from_secs(10),
                Arc::clone(&stop),
            )
            .await
        else {
            continue;
        };
        let Ok(client_tls) =
            pq_client_config(server_pin, client_signer, None, vec![MULTIPLEXED.to_vec()])
        else {
            continue;
        };
        let connector = TlsConnector::from(client_tls.config);
        let server_name = ServerName::try_from(SERVING_IDENTITY_NAME).expect("valid server name");
        let Ok(mut tls) =
            pq_tls_connect_with_context(&connector, server_name, carried, SignContext::local())
                .await
        else {
            continue;
        };
        if tls.write_all(&ECHO_PAYLOAD).await.is_err() || tls.flush().await.is_err() {
            continue;
        }
        let mut echo = [0u8; ECHO_PAYLOAD.len()];
        if tls.read_exact(&mut echo).await.is_ok() && echo == ECHO_PAYLOAD {
            let _ = tls.shutdown().await;
            return Ok((start.elapsed(), retries));
        }
    }
    bail!("carried reconnect failed after {max_attempts} attempts")
}

// ---------------------------------------------------------------------------
// Workload runners
// ---------------------------------------------------------------------------

async fn run_direct_workload(
    workload_name: &str,
    category: &'static str,
    kind: IdentityKind,
    burst_size: usize,
    reps: usize,
    provisional_p95_target_ms: Option<f64>,
    with_established_traffic_and_recovery: bool,
) -> Result<WorkloadResultJson> {
    let mut client_signers = Vec::with_capacity(burst_size + 1);
    let mut client_scheds = Vec::with_capacity(burst_size + 1);
    let mut pins = Vec::with_capacity(burst_size + 1);
    for i in 0..burst_size {
        let (s, sched) = scheduled_signer(kind, seed_for(0x20, i), 2);
        pins.push(s.fingerprint());
        client_signers.push(s);
        client_scheds.push(sched);
    }
    let (live_client, live_sched) = scheduled_signer(kind, seed_for(0x2F, 0), 1);
    pins.push(live_client.fingerprint());
    client_scheds.push(live_sched);

    let server = DirectBenchServer::start(kind, pins).await?;
    let expected_enrolled = server.eligibility.count();
    let server_pin = server.signer.fingerprint();

    // Open an already-established PQ mTLS connection before the stress burst if requested.
    let stop_live = Arc::new(AtomicBool::new(false));
    let live_ok = Arc::new(AtomicU64::new(0));
    let live_err = Arc::new(AtomicU64::new(0));
    let live_handle = if with_established_traffic_and_recovery {
        let tcp = TcpStream::connect(server.addr).await?;
        let tls_cfg = pq_client_config(server_pin, &live_client, None, vec![MULTIPLEXED.to_vec()])?;
        let connector = TlsConnector::from(tls_cfg.config);
        let server_name = ServerName::try_from(SERVING_IDENTITY_NAME)?;
        let mut live_stream =
            pq_tls_connect_with_context(&connector, server_name, tcp, SignContext::local()).await?;
        let stop_flag = Arc::clone(&stop_live);
        let ok_cnt = Arc::clone(&live_ok);
        let err_cnt = Arc::clone(&live_err);
        Some(tokio::spawn(async move {
            while !stop_flag.load(Ordering::Acquire) {
                if live_stream.write_all(&ECHO_PAYLOAD).await.is_err()
                    || live_stream.flush().await.is_err()
                {
                    err_cnt.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                let mut buf = [0u8; ECHO_PAYLOAD.len()];
                if live_stream.read_exact(&mut buf).await.is_ok() && buf == ECHO_PAYLOAD {
                    ok_cnt.fetch_add(1, Ordering::Relaxed);
                } else {
                    err_cnt.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let _ = live_stream.shutdown().await;
        }))
    } else {
        None
    };

    let res_before = ProcessSample::capture();
    let mut burst_latencies = Vec::with_capacity(reps);
    let mut indiv_latencies = Vec::with_capacity(reps * burst_size);
    let mut succeeded = 0u64;
    let mut failed = 0u64;
    let mut retries = 0u64;

    for rep in 0..reps {
        let barrier = Arc::new(Barrier::new(burst_size + 1));
        let mut tasks = Vec::with_capacity(burst_size);
        for (i, cli) in client_signers.iter().enumerate() {
            let b = Arc::clone(&barrier);
            let addr = server.addr;
            let signer = cli.clone();
            let seed = ((rep as u64) + 1) * 1000 + (i as u64);
            tasks.push(tokio::spawn(async move {
                b.wait().await;
                direct_reconnect_once(addr, server_pin, &signer, seed, 16).await
            }));
        }
        barrier.wait().await;
        let results = join_all(tasks).await;
        let mut last_success: Option<Duration> = None;
        for r in results {
            match r {
                Ok(Ok((d, r_cnt))) => {
                    succeeded += 1;
                    retries += r_cnt;
                    indiv_latencies.push(d);
                    last_success = Some(last_success.map_or(d, |prev| prev.max(d)));
                }
                _ => {
                    failed += 1;
                }
            }
        }
        if let Some(last) = last_success {
            burst_latencies.push(last);
        }
    }

    stop_live.store(true, Ordering::Release);
    if let Some(h) = live_handle {
        let _ = h.await;
    }

    let recovery_duration_ms = if with_established_traffic_and_recovery {
        let (rec_dur, _) =
            direct_reconnect_once(server.addr, server_pin, &client_signers[0], 99_999, 6).await?;
        Some(round3(rec_dur.as_secs_f64() * 1_000.0))
    } else {
        None
    };

    let res_after = ProcessSample::capture();
    let trust_intact = server.eligibility.count() == expected_enrolled
        && server.admission.available_slots() == SERVING_HANDSHAKES_AT_ONCE;
    let admission_json = AdmissionJson::from(&server.admission.metrics_snapshot());
    let serving_signing = SigningAggregateJson::from_schedulers(&[Arc::clone(&server.scheduler)]);
    let client_signing = SigningAggregateJson::from_schedulers(&client_scheds);
    server.shutdown();

    let burst_summary = LatencySummary::from_samples(&burst_latencies);
    let burst_json = LatencyMetricsJson::from(burst_summary);
    let provisional_p95_met = provisional_p95_target_ms
        .map(|limit| failed == 0 && burst_summary.samples == reps && burst_json.p95_ms <= limit);

    Ok(WorkloadResultJson {
        workload: workload_name.to_owned(),
        category,
        strategy: kind_label(kind).to_owned(),
        repetitions: reps,
        burst_size,
        serving_machines: 1,
        accounts: 1,
        expected_reconnects: (reps * burst_size) as u64,
        succeeded_reconnects: succeeded,
        failed_reconnects: failed,
        retries,
        burst_completion_latency: burst_json,
        individual_connection_latency: LatencyMetricsJson::from(LatencySummary::from_samples(
            &indiv_latencies,
        )),
        provisional_p95_target_ms,
        provisional_p95_met,
        serving_admission: admission_json,
        serving_signing,
        client_signing,
        relay_verification: None,
        established_traffic_succeeded: live_ok.load(Ordering::Relaxed),
        established_traffic_failed: live_err.load(Ordering::Relaxed),
        recovery_duration_ms,
        trust_records_intact: trust_intact,
        resources: ProcessSample::delta(&res_before, &res_after),
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_carried_workload(
    workload_name: &str,
    category: &'static str,
    kind: IdentityKind,
    serving_machine_count: usize,
    clients_per_server: usize,
    reps: usize,
    provisional_p95_target_ms: Option<f64>,
    relay_verifications_at_once: Option<u32>,
    relay_verification_queue: Option<usize>,
    measure_recovery: bool,
) -> Result<WorkloadResultJson> {
    let burst_size = serving_machine_count * clients_per_server;
    let relay_dir = tempfile::tempdir()?;
    let (relay, relay_addr, provider) = start_relay(
        &relay_dir,
        relay_verifications_at_once,
        relay_verification_queue,
    )
    .await?;
    let dialer = PqDialer::new();
    let stop = Arc::new(Stop::default());

    let mut server_scheds = Vec::with_capacity(serving_machine_count);
    let mut admissions = Vec::with_capacity(serving_machine_count);
    let mut presences = Vec::with_capacity(serving_machine_count);
    let mut server_tasks = Vec::with_capacity(serving_machine_count);
    let mut eligibilities = Vec::with_capacity(serving_machine_count);
    let mut expected_enrolled_counts = Vec::with_capacity(serving_machine_count);

    let mut client_pairs: Vec<(Fingerprint, IdentitySigner)> = Vec::with_capacity(burst_size);
    let mut client_scheds: Vec<Arc<ScheduledSigner>> = Vec::with_capacity(burst_size + 1);
    let mut live_target: Option<(Fingerprint, IdentitySigner)> = None;

    for s_idx in 0..serving_machine_count {
        let subject = format!("bench-acct-{s_idx}");
        let username = format!("bench-user-{s_idx}");
        let (srv_signer, srv_sched) = scheduled_signer(kind, seed_for(0x40, s_idx), 4);
        log_in_v2(
            &dialer,
            &relay_addr,
            &provider,
            &subject,
            &username,
            &srv_signer,
            &format!("srv-{s_idx}"),
        )
        .await?;

        let mut pins = Vec::with_capacity(clients_per_server + 1);
        for c_idx in 0..clients_per_server {
            let global_c = s_idx * clients_per_server + c_idx;
            let (cli_signer, cli_sched) = scheduled_signer(kind, seed_for(0x60, global_c), 2);
            log_in_v2(
                &dialer,
                &relay_addr,
                &provider,
                &subject,
                &username,
                &cli_signer,
                &format!("cli-{global_c}"),
            )
            .await?;
            pins.push(cli_signer.fingerprint());
            client_pairs.push((srv_signer.fingerprint(), cli_signer));
            client_scheds.push(cli_sched);
        }

        if measure_recovery && s_idx == 0 {
            let (live_signer, live_sched) = scheduled_signer(kind, seed_for(0x7F, 0), 1);
            log_in_v2(
                &dialer,
                &relay_addr,
                &provider,
                &subject,
                &username,
                &live_signer,
                "cli-live-established",
            )
            .await?;
            pins.push(live_signer.fingerprint());
            live_target = Some((srv_signer.fingerprint(), live_signer));
            client_scheds.push(live_sched);
        }

        expected_enrolled_counts.push(pins.len());
        let elig = Arc::new(EnrolledSet::new(pins));
        let direct_tls =
            pq_server_config(&srv_signer, elig.clone(), vec![MULTIPLEXED.to_vec()], false)?;
        let carried_tls =
            pq_server_config(&srv_signer, elig.clone(), vec![MULTIPLEXED.to_vec()], true)?;
        let admission = ServingHandshakeAdmission::default();
        let mut mux = PqServingMultiplexer::start(
            admission.clone(),
            TlsAcceptor::from(direct_tls.config),
            TlsAcceptor::from(carried_tls.config),
            256,
        );
        let carried_inbox = mux.carried_inbox();

        let mut presence = PqRelayPresence::start(
            dialer.clone(),
            relay_addr.clone(),
            srv_signer.clone(),
            carried_inbox,
            Arc::clone(&stop),
            PqRelayPresenceConfig {
                answer_timeout: Duration::from_secs(10),
                handshake_timeout: Duration::from_secs(10),
                retry_initial: Duration::from_millis(15),
                retry_max: Duration::from_millis(120),
                max_take_ups_at_once: RELAY_TAKE_UPS_AT_ONCE,
                jitter_seed: Some(s_idx as u64 + 1),
            },
        );
        if !tokio::time::timeout(Duration::from_secs(10), presence.wait_until_waiting())
            .await
            .context("wait for serving relay presence")?
        {
            bail!("serving-{s_idx} never became waiting at relay");
        }

        let task = tokio::spawn(async move {
            while let Some(mut conn) = mux.next_established().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    loop {
                        match conn.stream.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if conn.stream.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                                if conn.stream.flush().await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    let _ = conn.stream.shutdown().await;
                });
            }
            mux.shutdown();
        });

        server_scheds.push(srv_sched);
        admissions.push(admission);
        presences.push(presence);
        server_tasks.push(task);
        eligibilities.push(elig);
    }

    // Open an already-established carried PQ mTLS connection before the distributed stress
    // burst so live established traffic is verified continuously under load (#1124, #1129).
    let stop_live = Arc::new(AtomicBool::new(false));
    let live_ok = Arc::new(AtomicU64::new(0));
    let live_err = Arc::new(AtomicU64::new(0));
    let live_handle = if let Some((live_srv_pin, live_client)) = live_target {
        let carried = dialer
            .join(
                &relay_addr,
                &live_client,
                live_srv_pin,
                Duration::from_secs(10),
                Arc::clone(&stop),
            )
            .await
            .map_err(|err| anyhow::anyhow!("open live established carried stream: {err:?}"))?;
        let tls_cfg =
            pq_client_config(live_srv_pin, &live_client, None, vec![MULTIPLEXED.to_vec()])?;
        let connector = TlsConnector::from(tls_cfg.config);
        let server_name = ServerName::try_from(SERVING_IDENTITY_NAME)?;
        let mut live_stream =
            pq_tls_connect_with_context(&connector, server_name, carried, SignContext::local())
                .await?;
        let stop_flag = Arc::clone(&stop_live);
        let ok_cnt = Arc::clone(&live_ok);
        let err_cnt = Arc::clone(&live_err);
        Some(tokio::spawn(async move {
            while !stop_flag.load(Ordering::Acquire) {
                if live_stream.write_all(&ECHO_PAYLOAD).await.is_err()
                    || live_stream.flush().await.is_err()
                {
                    err_cnt.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                let mut buf = [0u8; ECHO_PAYLOAD.len()];
                if live_stream.read_exact(&mut buf).await.is_ok() && buf == ECHO_PAYLOAD {
                    ok_cnt.fetch_add(1, Ordering::Relaxed);
                } else {
                    err_cnt.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let _ = live_stream.shutdown().await;
        }))
    } else {
        None
    };

    let res_before = ProcessSample::capture();
    let mut burst_latencies = Vec::with_capacity(reps);
    let mut indiv_latencies = Vec::with_capacity(reps * burst_size);
    let mut succeeded = 0u64;
    let mut failed = 0u64;
    let mut retries = 0u64;

    for rep in 0..reps {
        let barrier = Arc::new(Barrier::new(burst_size + 1));
        let mut tasks = Vec::with_capacity(burst_size);
        for (i, (srv_pin, cli_signer)) in client_pairs.iter().enumerate() {
            let b = Arc::clone(&barrier);
            let d = dialer.clone();
            let addr = relay_addr.clone();
            let pin = *srv_pin;
            let signer = cli_signer.clone();
            let st = Arc::clone(&stop);
            let seed = ((rep as u64) + 1) * 10_000 + (i as u64);
            tasks.push(tokio::spawn(async move {
                b.wait().await;
                carried_reconnect_once(&d, &addr, pin, &signer, st, seed, 16).await
            }));
        }
        barrier.wait().await;
        let results = join_all(tasks).await;
        let mut last_success: Option<Duration> = None;
        for r in results {
            match r {
                Ok(Ok((d, r_cnt))) => {
                    succeeded += 1;
                    retries += r_cnt;
                    indiv_latencies.push(d);
                    last_success = Some(last_success.map_or(d, |prev| prev.max(d)));
                }
                _ => {
                    failed += 1;
                }
            }
        }
        if let Some(last) = last_success {
            burst_latencies.push(last);
        }
    }

    stop_live.store(true, Ordering::Release);
    if let Some(h) = live_handle {
        let _ = h.await;
    }

    let recovery_duration_ms = if measure_recovery {
        let (srv_pin, ref cli_signer) = client_pairs[0];
        let (rec_dur, _) = carried_reconnect_once(
            &dialer,
            &relay_addr,
            srv_pin,
            cli_signer,
            Arc::clone(&stop),
            777_777,
            8,
        )
        .await?;
        Some(round3(rec_dur.as_secs_f64() * 1_000.0))
    } else {
        None
    };

    let res_after = ProcessSample::capture();
    let relay_snap = relay
        .workload_metrics()
        .context("relay workload metrics unavailable")?;
    let relay_json = RelayVerificationJson::from(relay_snap);
    let trust_intact = eligibilities
        .iter()
        .zip(&expected_enrolled_counts)
        .all(|(e, expected)| e.count() == *expected)
        && admissions
            .iter()
            .all(|a| a.available_slots() == SERVING_HANDSHAKES_AT_ONCE);

    let admission_json = aggregate_admissions(&admissions);
    let serving_signing = SigningAggregateJson::from_schedulers(&server_scheds);
    let client_signing = SigningAggregateJson::from_schedulers(&client_scheds);

    for p in presences {
        p.shutdown();
    }
    for a in admissions {
        a.shutdown();
    }
    for t in server_tasks {
        t.abort();
    }
    relay.shutdown().await?;

    let burst_summary = LatencySummary::from_samples(&burst_latencies);
    let burst_json = LatencyMetricsJson::from(burst_summary);
    let provisional_p95_met = provisional_p95_target_ms
        .map(|limit| failed == 0 && burst_summary.samples == reps && burst_json.p95_ms <= limit);

    Ok(WorkloadResultJson {
        workload: workload_name.to_owned(),
        category,
        strategy: kind_label(kind).to_owned(),
        repetitions: reps,
        burst_size,
        serving_machines: serving_machine_count,
        accounts: serving_machine_count,
        expected_reconnects: (reps * burst_size) as u64,
        succeeded_reconnects: succeeded,
        failed_reconnects: failed,
        retries,
        burst_completion_latency: burst_json,
        individual_connection_latency: LatencyMetricsJson::from(LatencySummary::from_samples(
            &indiv_latencies,
        )),
        provisional_p95_target_ms,
        provisional_p95_met,
        serving_admission: admission_json,
        serving_signing,
        client_signing,
        relay_verification: Some(relay_json),
        established_traffic_succeeded: live_ok.load(Ordering::Relaxed),
        established_traffic_failed: live_err.load(Ordering::Relaxed),
        recovery_duration_ms,
        trust_records_intact: trust_intact,
        resources: ProcessSample::delta(&res_before, &res_after),
    })
}

fn print_markdown_table(report: &SuiteReportJson) {
    println!(
        "# Post-quantum workload rehearsal ({} / {}, {} cores)",
        report.os, report.arch, report.cpu_cores
    );
    println!(
        "> **Scope**: `{}` (`{}`) — rehearsal / sizing evidence only, NOT physical hardware sign-off. `Proc Peak RSS` is the process-wide high-water mark (`ru_maxrss`); run one `--workload` per process for isolated per-workload peak RSS.\n",
        report.environment_kind, report.sign_off_status
    );
    println!(
        "| Workload | Strategy | Reps × Burst | Failed | Retries | p50 (ms) | p95 (ms) | p99 (ms) | Worst (ms) | Prov. p95 | Srv flight B | CPU u+s (ms) | Proc Peak RSS (MiB) | Threads | FDs | Live ok/err | Relay verify ok/shed | Recovery (ms) |"
    );
    println!(
        "| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | --- | --- | --- | --- | ---: |"
    );
    for r in &report.results {
        let prov = match (r.provisional_p95_target_ms, r.provisional_p95_met) {
            (Some(t), Some(true)) => format!("<{t:.0} ms (met)"),
            (Some(t), Some(false)) => format!("<{t:.0} ms (MISSED)"),
            _ => "stress (none)".to_owned(),
        };
        let rss_mib = r.resources.process_peak_rss_bytes.map_or_else(
            || "-".to_owned(),
            |b| format!("{:.1}", b as f64 / 1_048_576.0),
        );
        let threads = match (r.resources.threads_before, r.resources.threads_after) {
            (Some(a), Some(b)) => format!("{a}->{b}"),
            _ => "-".to_owned(),
        };
        let fds = match (r.resources.open_fds_before, r.resources.open_fds_after) {
            (Some(a), Some(b)) => format!("{a}->{b}"),
            _ => "-".to_owned(),
        };
        let live = if r.established_traffic_succeeded > 0 || r.established_traffic_failed > 0 {
            format!(
                "{}/{}",
                r.established_traffic_succeeded, r.established_traffic_failed
            )
        } else {
            "-".to_owned()
        };
        let relay = r.relay_verification.as_ref().map_or_else(
            || "-".to_owned(),
            |rv| format!("{}/{}", rv.verifications_succeeded, rv.verifications_shed),
        );
        let rec = r
            .recovery_duration_ms
            .map_or_else(|| "-".to_owned(), |v| format!("{v:.1}"));
        let fmt_ms = |v: f64| {
            if r.burst_completion_latency.samples == 0 {
                "-".to_owned()
            } else {
                format!("{v:.1}")
            }
        };
        println!(
            "| {} | {} | {}×{} | {} | {} | {} | {} | {} | {} | {} | {} | {:.0} | {} | {} | {} | {} | {} | {} |",
            r.workload,
            r.strategy,
            r.repetitions,
            r.burst_size,
            r.failed_reconnects,
            r.retries,
            fmt_ms(r.burst_completion_latency.p50_ms),
            fmt_ms(r.burst_completion_latency.p95_ms),
            fmt_ms(r.burst_completion_latency.p99_ms),
            fmt_ms(r.burst_completion_latency.worst_ms),
            prov,
            r.serving_admission.server_flight_bytes_max,
            r.resources.user_cpu_ms + r.resources.system_cpu_ms,
            rss_mib,
            threads,
            fds,
            live,
            relay,
            rec,
        );
    }
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if cli.reps == 0 || cli.stress_reps == 0 {
        bail!("--reps and --stress-reps must be >= 1");
    }

    let workloads: Vec<WorkloadSelection> = match cli.workload {
        WorkloadSelection::All => vec![
            WorkloadSelection::OneDirectLan,
            WorkloadSelection::TenDirectLan,
            WorkloadSelection::TenCarriedOneServer,
            WorkloadSelection::SixtyFourDistributedCarried,
            WorkloadSelection::Stress64OneServer,
            WorkloadSelection::Stress256Distributed,
        ],
        single => vec![single],
    };

    let mut results = Vec::new();
    for kind in cli.strategy.kinds() {
        for &w in &workloads {
            let res = match w {
                WorkloadSelection::OneDirectLan => {
                    run_direct_workload(
                        "one-direct-lan",
                        "ordinary",
                        kind,
                        1,
                        cli.reps,
                        Some(500.0),
                        false,
                    )
                    .await?
                }
                WorkloadSelection::TenDirectLan => {
                    run_direct_workload(
                        "ten-direct-lan",
                        "ordinary",
                        kind,
                        10,
                        cli.reps,
                        Some(2_000.0),
                        false,
                    )
                    .await?
                }
                WorkloadSelection::TenCarriedOneServer => {
                    run_carried_workload(
                        "ten-carried-one-server",
                        "ordinary",
                        kind,
                        1,
                        10,
                        cli.reps,
                        Some(5_000.0),
                        cli.relay_verifications_at_once,
                        cli.relay_verification_queue,
                        false,
                    )
                    .await?
                }
                WorkloadSelection::SixtyFourDistributedCarried => {
                    run_carried_workload(
                        "sixty-four-distributed-carried",
                        "ordinary",
                        kind,
                        8,
                        8,
                        cli.reps,
                        Some(5_000.0),
                        cli.relay_verifications_at_once,
                        cli.relay_verification_queue,
                        false,
                    )
                    .await?
                }
                WorkloadSelection::Stress64OneServer => {
                    run_direct_workload(
                        "stress-64-one-server",
                        "stress",
                        kind,
                        64,
                        cli.stress_reps,
                        None,
                        true,
                    )
                    .await?
                }
                WorkloadSelection::Stress256Distributed => {
                    run_carried_workload(
                        "stress-256-distributed",
                        "stress",
                        kind,
                        16,
                        16,
                        cli.stress_reps,
                        None,
                        cli.relay_verifications_at_once,
                        cli.relay_verification_queue,
                        true,
                    )
                    .await?
                }
                WorkloadSelection::All => unreachable!(),
            };
            results.push(res);
        }
    }

    let report = SuiteReportJson {
        environment_kind: "loopback_rehearsal_not_physical_signoff",
        sign_off_status: "rehearsal_only_physical_validation_pending",
        os: sysinfo::System::long_os_version().unwrap_or_else(|_| std::env::consts::OS.to_owned()),
        arch: std::env::consts::ARCH.to_owned(),
        cpu_cores: std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1),
        ordinary_repetitions: cli.reps,
        stress_repetitions: cli.stress_reps,
        results,
    };

    if cli.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_markdown_table(&report);
    }

    if !cli.allow_ordinary_failures {
        for r in &report.results {
            if r.category == "ordinary" && r.failed_reconnects > 0 {
                bail!(
                    "ordinary workload {} ({}) had {} failed reconnects (zero required)",
                    r.workload,
                    r.strategy,
                    r.failed_reconnects
                );
            }
            if !r.trust_records_intact {
                bail!(
                    "workload {} ({}) did not preserve trust records or handshake slots",
                    r.workload,
                    r.strategy
                );
            }
        }
    }

    Ok(())
}
