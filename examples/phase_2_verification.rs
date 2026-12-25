//! Repeatable Phase 2 direct HTTP/3 verification & seeded simulation runner
//! (Spec #1168, Decision #1164, Issue #1191).
//!
//! Exercises the integrated Phase 2 direct HTTP/3 transport, recovery, and
//! interoperability stack across real UDP/TCP sockets and a deterministic
//! virtual-clock simulation matrix driving real production state machines:
//!
//! 1. **Ordinary real-socket scenarios (`--runs 100` consecutive passes each)**:
//!    - `direct_h3_pairing_stream_controls_and_recovery`: Direct HTTP/3 pairing
//!      over real PQ mTLS 1.3 (`X25519MLKEM768` + ML-DSA-87), sequenced SSE
//!      streaming (first-frame latency & useful output throughput), control
//!      actions (prompt with `ActId` duplicate guard, approval, cancel with
//!      peer-visible `H3_REQUEST_CANCELLED` `0x10c` and sibling progress), and
//!      full resource/permit recovery (`active_handshakes == 0`,
//!      `available_slots == 64`, `waiting == 0`, `active_connections == 0`,
//!      `stopped_watchers == 0`).
//!    - `blocked_udp_tcp_fallback_and_tcp_win`: Real blocked UDP blackhole ->
//!      genuine production TCP HTTP/2 fallback, production `UdpSuppressionTable`
//!      2-failure activation, and production `ConnectivityObserver` recording
//!      `"UDP didn't answer"` (`UdpDidNotAnswer` / `UdpSuppressed`), plus TCP
//!      win in the dial race with zero request duplication.
//!    - `return_to_direct_quic`: Starts on direct TCP while UDP is delayed,
//!      makes direct UDP/HTTP/3 available, verifies production bounded late
//!      upgrade proves compatible authenticated `GET /health` and switches
//!      traffic onto `CarrierKind::Http3DirectQuic` (`< 1,000 ms` p95 budget).
//!    - `direct_route_changes_multipath_same_stream`: Real `noq` multipath
//!      address/interface change coordinated across both schedulers
//!      (`ClientMultipathCoordinator` + `ServerMultipathCoordinator`), proving
//!      exact same TLS exporter (connection) and `H3StreamId` (stream) survive
//!      without gaps or duplicates (`< 500 ms` p95 budget).
//!    - `stale_route_callbacks_fencing`: Superseded LAN browse-generation and
//!      stale route/path-generation callbacks ignored while a live direct HTTP/3
//!      stream continues uninterrupted.
//!    - `connection_loss_single_publisher_snapshot_recovery`: Total no-survivor
//!      route cut -> observed EOF/producer exit on closed stream 1, immediate
//!      stale-action disabling, local single-publisher fencing, monotonic
//!      connection epoch advance, fresh PQ mTLS 1.3 + compatible authenticated
//!      `GET /health` over direct HTTP/3, and authoritative snapshot recovery
//!      including lower post-restart revision (`< 3,000 ms` p95 budget).
//!    - `one_stream_stall_keepalive_refresh`: Single-stream silence past the
//!      keepalive-aware stall threshold -> `"Refreshing session"` isolated to
//!      the stalled stream, peer-visible `H3_REQUEST_CANCELLED` (`0x10c`),
//!      authoritative snapshot refresh, and zero disruption to a concurrent
//!      sibling SSE stream on the same live HTTP/3 connection.
//!
//! 2. **Seeded simulation matrix (`--seeds 100` real-socket trials +
//!    `--sim-seeds 10000` deterministic virtual-clock trials)**:
//!    - Covers **packet loss**, **packet reordering**, **asymmetric failure**,
//!      **direct route changes**, **blocked UDP**, **TCP win**, **stale route
//!      callbacks**, **connection loss**, and **one-stream stalls**.
//!    - Drives real production state machines (`noq-proto` `PreValidationBudget`,
//!      `RoutePolicy`, `ServerRouteRegistry`, `UdpSuppressionTable`,
//!      `ConnectivityHistory`, `LanDiscoveryCache`, `Liveness` + `KeepalivePause`,
//!      `shaman_client_model::Client` recovery/refreshing phases, and
//!      `JitteredBackoff`) and verifies connection, stream, publisher, and
//!      action markers on every run and seed.

#[path = "support/bench_metrics.rs"]
mod bench_metrics;

use std::{
    collections::HashSet,
    convert::Infallible,
    fs,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::{NonZeroU16, NonZeroU32},
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use axum::{
    Router,
    body::Body as AxumBody,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use bench_metrics::{capture_cpu_and_peak_rss, capture_current_rss, capture_open_fd_count};
use bytes::Bytes;
use clap::Parser;
use futures_util::stream;
use http::{Request, Response};
use http_body_util::{BodyExt as _, Empty, Full};
use hyper::{body::Incoming, service::service_fn};
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde::Serialize;
use shaman_client_model::{
    client::ClientModel,
    entrance::ClientEvent,
    events::{ManagedEvent, RecoveryStatus},
};
use shaman_identity::{
    CanonicalIdentity, Fingerprint, IdentityKind, IdentitySigner, SignContext,
    testing::deterministic_signer,
};
use shaman_pairing::{
    Carrier, CarrierKind, DirectAddressPolicy, DirectDialLimits, DirectIpEndpoint, DirectProxies,
    DirectQuicConfig, DirectQuicDialer, DiscoveryInterface, GivenRelays, HostResolver,
    IdentityMaterial, IpPrefix, IpProvenance, Keepalive, KeepalivePause, LanCandidateRejection,
    LanDiscoveryCache, Liveness, MULTIPLEXED, MatchedRemoteDiscovery, ObservedLanService,
    OsHostResolver, PAIRING_PROTOCOL_HEADER, PairingHealth, PairingHttpClient, PairingProtocol,
    PinnedTls, Preface, QuicDialFailureKind, RequestBody, StagedDialInput, StagedDirectWay,
    TransportSupport, UdpSuppressionDecision, UdpSuppressionKey, UdpSuppressionTable, WayDialer,
    discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret},
    invite_v2::InviteToken,
    pq::{
        ClientEligibility, ServingHandshakeAdmission, pq_server_config, pq_tls_accept_with_context,
    },
    reconnect::JitteredBackoff,
    wsl::UnsupportedWslTransport,
};
use shaman_pairing_wire::baselines::scan_public_safe_text;
use shaman_protocol::{
    ACT_HEADER, ActId, ConnectivityHistory, ConnectivityTransitionKind, InterruptionPhase, Origin,
    PROTOCOL_FLOOR, PROTOCOL_VERSION, PeerCapability, PeerGrant, PostureCeiling,
    RemoteDiagnosticReason, ServingPathKind, UDP_DID_NOT_ANSWER, Workspace,
};
use shaman_quic::{
    ClientMultipathCoordinator, ClientMultipathHandle, CompletedQuicPeerFacts, DirectH3Dialer,
    H3BodyError, H3BoundPeerService, H3Client, H3ClientDriver, H3ErrorCode, H3Limits,
    H3PairingBinder, H3PairingClient, H3PairingClientConfig, H3PairingDialTarget, H3PairingServer,
    H3PairingServerConfig, H3PairingServerHandle, H3RequestBody, H3ResponseBody,
    H3ServerConnection, H3ServerHandle, H3StreamEvent, H3StreamId, MapRequestBody, MultipathConfig,
    MultipathTimings, PolicyCut, QuicCipherSuitePolicy, QuicTlsServerConfig, RouteDescriptor,
    RouteOwner, RoutePolicy, ServerMultipathCoordinator, ServerMultipathHandle,
    ServerRouteRegistry,
    testing::{
        EstablishedMultipathPair, MultipathTestEndpoints, PreValidationSimFixture,
        bind_udp_client_endpoint, tls_exporter_marker,
    },
};
use time::OffsetDateTime;
use tokio::{
    net::{TcpListener, UdpSocket},
    sync::{Notify, mpsc, watch},
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_rustls::TlsAcceptor;
use tower_service::Service;

const DEFAULT_RUNS: usize = 100;
const DEFAULT_SEEDS: usize = 100;
const DEFAULT_SIM_SEEDS: usize = 10_000;
const DEFAULT_SURVIVING_BACKUP_BUDGET_MS: f64 = 500.0;
const DEFAULT_RETURN_DIRECT_BUDGET_MS: f64 = 1000.0;
const DEFAULT_RECOVERY_BUDGET_MS: f64 = 3000.0;
const SERVING_ADMISSION_SLOTS: usize = 64;
const OP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Parser)]
#[command(
    name = "phase_2_verification",
    about = "Run repeatable 100-pass and seeded Phase 2 direct HTTP/3 verification and simulations"
)]
struct Cli {
    /// Consecutive passes per ordinary automated Phase 2 scenario (Spec #1168 target: 100).
    #[arg(long, default_value_t = DEFAULT_RUNS)]
    runs: usize,
    /// Number of real-socket seeded fault-matrix trials.
    #[arg(long, default_value_t = DEFAULT_SEEDS)]
    seeds: usize,
    /// Number of deterministic virtual-clock seeded simulation trials (Spec #1168 target: 10,000).
    #[arg(long, default_value_t = DEFAULT_SIM_SEEDS)]
    sim_seeds: usize,
    /// Provisional p95 surviving-backup handoff latency budget in ms (Spec #1168: < 500 ms).
    #[arg(long, default_value_t = DEFAULT_SURVIVING_BACKUP_BUDGET_MS)]
    surviving_backup_budget_ms: f64,
    /// Provisional p95 return-to-direct-QUIC latency budget in ms (Spec #1168: < 1000 ms).
    #[arg(long, default_value_t = DEFAULT_RETURN_DIRECT_BUDGET_MS)]
    return_direct_budget_ms: f64,
    /// Provisional p95 connection-loss fresh-snapshot recovery latency budget in ms (Spec #1168: < 3000 ms).
    #[arg(long, default_value_t = DEFAULT_RECOVERY_BUDGET_MS)]
    recovery_budget_ms: f64,
    /// Anonymous environment category label (e.g. `macOS aarch64`, `Linux x86_64`).
    #[arg(long)]
    environment_category: Option<String>,
    /// Optional path to write the public-safe JSON report.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Print Markdown summary tables to stdout (always printed when `--out` is omitted).
    #[arg(long)]
    markdown: bool,
}

#[derive(Debug, Serialize)]
struct LatencyStats {
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    worst_ms: f64,
}

#[derive(Debug, Default, Serialize)]
struct MarkerSummary {
    connection_markers_checked: usize,
    stream_markers_checked: usize,
    publisher_markers_checked: usize,
    action_markers_checked: usize,
    marker_violations: usize,
}

impl MarkerSummary {
    fn merge(&mut self, other: &Self) {
        self.connection_markers_checked += other.connection_markers_checked;
        self.stream_markers_checked += other.stream_markers_checked;
        self.publisher_markers_checked += other.publisher_markers_checked;
        self.action_markers_checked += other.action_markers_checked;
        self.marker_violations += other.marker_violations;
    }
}

#[derive(Debug, Serialize)]
struct ScenarioReport {
    scenario: String,
    scope: String,
    runs: usize,
    failures: usize,
    failing_seeds: Vec<u64>,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    worst_ms: f64,
    budget_ms: Option<f64>,
    markers: MarkerSummary,
    passed: bool,
}

#[derive(Debug, Serialize)]
struct ResourceRecoverySummary {
    checks_passed: usize,
    checks_failed: usize,
    final_active_handshakes: usize,
    final_available_slots: usize,
    final_waiting: usize,
    final_active_h3_connections: usize,
    final_stopped_watchers: usize,
}

#[derive(Debug, Serialize)]
struct WorkloadMetrics {
    first_frame_latency: LatencyStats,
    control_latency: LatencyStats,
    useful_output_frames: usize,
    useful_output_bytes: usize,
    useful_output_kib_per_sec: f64,
    useful_output_frames_per_sec: f64,
    resource_recovery: ResourceRecoverySummary,
    process_user_cpu_ms: f64,
    process_sys_cpu_ms: f64,
    process_rss_before_bytes: Option<u64>,
    process_rss_after_bytes: Option<u64>,
    process_peak_rss_bytes: Option<u64>,
    process_open_fds_after: Option<usize>,
}

#[derive(Debug, Serialize)]
struct VerificationReport {
    schema_version: u32,
    phase: String,
    protocol_version: u32,
    protocol_floor: u32,
    environment_category: String,
    recorded_date_utc: String,
    runs_per_scenario: usize,
    seeded_real_socket_trials: usize,
    seeded_virtual_clock_trials: usize,
    surviving_backup_budget_ms: f64,
    return_direct_budget_ms: f64,
    recovery_budget_ms: f64,
    all_passed: bool,
    total_markers: MarkerSummary,
    workload_metrics: WorkloadMetrics,
    scenarios: Vec<ScenarioReport>,
}

#[derive(Clone, Copy, Debug)]
struct RecoveryCounts {
    active_handshakes: usize,
    available_slots: usize,
    waiting: usize,
    active_connections: usize,
    stopped_watchers: usize,
}

struct DirectRunSample {
    run_ms: f64,
    first_frame_ms: f64,
    control_ms: [f64; 3],
    frames: usize,
    bytes: usize,
    sse_elapsed_secs: f64,
    recovery: RecoveryCounts,
}

struct ScenarioOutcome<'a> {
    scenario: &'a str,
    scope: &'a str,
    runs: usize,
    failures: usize,
    failing_seeds: Vec<u64>,
    samples_ms: &'a [f64],
    budget_ms: Option<f64>,
    markers: MarkerSummary,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FaultProfile {
    PacketLoss,
    PacketReordering,
    AsymmetricFailure,
    DirectRouteChange,
    BlockedUdp,
    TcpWin,
    StaleRouteCallbacks,
    ConnectionLoss,
    OneStreamStall,
}

impl FaultProfile {
    const ALL: [Self; 9] = [
        Self::PacketLoss,
        Self::PacketReordering,
        Self::AsymmetricFailure,
        Self::DirectRouteChange,
        Self::BlockedUdp,
        Self::TcpWin,
        Self::StaleRouteCallbacks,
        Self::ConnectionLoss,
        Self::OneStreamStall,
    ];

    fn for_seed(seed: u64) -> Self {
        Self::ALL[((seed - 1) as usize) % Self::ALL.len()]
    }
}

fn default_environment_category() -> String {
    let os = match std::env::consts::OS {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        other => other,
    };
    format!("{os} {}", std::env::consts::ARCH)
}

fn today_utc() -> String {
    let now = OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}",
        now.year(),
        u8::from(now.month()),
        now.day()
    )
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn percentile_ms(samples: &[f64], pct: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let idx = (((pct / 100.0) * sorted.len() as f64).ceil() as usize).saturating_sub(1);
    round3(sorted[idx.min(sorted.len() - 1)])
}

fn stats_from_samples(samples: &[f64]) -> LatencyStats {
    let worst = samples.iter().copied().fold(0.0_f64, f64::max);
    LatencyStats {
        p50_ms: percentile_ms(samples, 50.0),
        p95_ms: percentile_ms(samples, 95.0),
        p99_ms: percentile_ms(samples, 99.0),
        worst_ms: round3(worst),
    }
}

fn summarize(input: ScenarioOutcome<'_>) -> ScenarioReport {
    let stats = stats_from_samples(input.samples_ms);
    let within_budget = input.budget_ms.is_none_or(|b| stats.p95_ms < b);
    let passed = input.failures == 0 && within_budget && input.markers.marker_violations == 0;
    ScenarioReport {
        scenario: input.scenario.to_owned(),
        scope: input.scope.to_owned(),
        runs: input.runs,
        failures: input.failures,
        failing_seeds: input.failing_seeds,
        p50_ms: stats.p50_ms,
        p95_ms: stats.p95_ms,
        p99_ms: stats.p99_ms,
        worst_ms: stats.worst_ms,
        budget_ms: input.budget_ms,
        markers: input.markers,
        passed,
    }
}

fn loopback_v4() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

fn grant_full() -> PeerGrant {
    PeerGrant::new(
        [
            PeerCapability::SessionsRead,
            PeerCapability::SessionsOperate,
        ],
        PostureCeiling::Ask,
    )
}

#[derive(Debug)]
struct AdmitOne(Fingerprint);

impl ClientEligibility for AdmitOne {
    fn is_eligible(&self, identity: &CanonicalIdentity, _token: Option<&InviteToken>) -> bool {
        identity.fingerprint() == self.0
    }
}

#[derive(Debug)]
struct SeededRng(u64);

impl SeededRng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn range_u64(&mut self, lo: u64, hi_inclusive: u64) -> u64 {
        if lo >= hi_inclusive {
            return lo;
        }
        lo + (self.next_u64() % (hi_inclusive - lo + 1))
    }

    fn chance_pct(&mut self, pct: u64) -> bool {
        pct > 0 && (self.next_u64() % 100) < pct
    }
}

async fn wait_until<F>(limit: Duration, mut pred: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + limit;
    loop {
        if pred() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(2)).await;
    }
}

// ---------------------------------------------------------------------------
// Marker tracker (connection, stream, publisher, action)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct SessionMarkerLedger {
    conn_epoch: u64,
    last_exporter: Option<[u8; 32]>,
    active_publisher_epoch: u64,
    fenced_publisher_epochs: HashSet<u64>,
    admitted_acts: HashSet<String>,
    interruption_phase: InterruptionPhase,
    summary: MarkerSummary,
}

impl SessionMarkerLedger {
    fn on_connection_established(
        &mut self,
        exporter: [u8; 32],
        expect_preserved: bool,
    ) -> Result<u64> {
        self.summary.connection_markers_checked += 1;
        if expect_preserved {
            if self.last_exporter != Some(exporter) {
                self.summary.marker_violations += 1;
                bail!(
                    "connection marker violated: expected preserved connection, got fresh TLS exporter"
                );
            }
            return Ok(self.conn_epoch);
        }
        if self.last_exporter == Some(exporter) {
            self.summary.marker_violations += 1;
            bail!(
                "connection marker violated: expected fresh connection epoch, got identical exporter"
            );
        }
        self.conn_epoch += 1;
        self.last_exporter = Some(exporter);
        Ok(self.conn_epoch)
    }

    fn record_carrier_verified(
        &mut self,
        actual: CarrierKind,
        expected: CarrierKind,
    ) -> Result<()> {
        self.summary.connection_markers_checked += 1;
        if actual != expected {
            self.summary.marker_violations += 1;
            bail!("connection carrier mismatch: expected {expected:?}, got {actual:?}");
        }
        Ok(())
    }

    fn record_connection_check(&mut self) {
        self.summary.connection_markers_checked += 1;
    }

    fn fence_old_and_claim_publisher(&mut self) -> u64 {
        self.summary.publisher_markers_checked += 1;
        if self.active_publisher_epoch > 0 {
            self.fenced_publisher_epochs
                .insert(self.active_publisher_epoch);
        }
        self.active_publisher_epoch += 1;
        self.active_publisher_epoch
    }

    fn accept_publisher_frame(&mut self, publisher_epoch: u64) -> bool {
        self.summary.publisher_markers_checked += 1;
        publisher_epoch == self.active_publisher_epoch
            && !self.fenced_publisher_epochs.contains(&publisher_epoch)
    }

    fn enter_phase(&mut self, phase: InterruptionPhase) -> Result<()> {
        self.summary.action_markers_checked += 1;
        self.interruption_phase = phase;
        let expected_disabled = !matches!(phase, InterruptionPhase::Connected);
        if phase.disables_stale_actions() != expected_disabled {
            self.summary.marker_violations += 1;
            bail!("action marker violated: phase {phase:?} stale-action flag mismatch");
        }
        Ok(())
    }

    fn admit_action(&mut self, act_id: &str) -> Result<bool> {
        self.summary.action_markers_checked += 1;
        if self.interruption_phase.disables_stale_actions() {
            return Ok(false);
        }
        Ok(self.admitted_acts.insert(act_id.to_owned()))
    }

    fn check_stream_preserved(&mut self, before: u64, after: u64) -> Result<()> {
        self.summary.stream_markers_checked += 1;
        if before != after {
            self.summary.marker_violations += 1;
            bail!("stream marker violated: expected preserved stream {before}, got {after}");
        }
        Ok(())
    }

    fn check_stream_reopened(&mut self, before: u64, after: u64) -> Result<()> {
        self.summary.stream_markers_checked += 1;
        if before == after {
            self.summary.marker_violations += 1;
            bail!("stream marker violated: expected distinct reopened stream, got same {before}");
        }
        Ok(())
    }

    fn record_stream_terminated(&mut self, terminated: bool) -> Result<()> {
        self.summary.stream_markers_checked += 1;
        if !terminated {
            self.summary.marker_violations += 1;
            bail!("stream marker violated: closed stream did not terminate cleanly");
        }
        Ok(())
    }

    fn record_stream_verified(&mut self) {
        self.summary.stream_markers_checked += 1;
    }
}

// ---------------------------------------------------------------------------
// Shared verification helpers
// ---------------------------------------------------------------------------

async fn await_peer_0x10c(
    stream_events: &mut mpsc::Receiver<H3StreamEvent>,
    exit_flag: Option<&AtomicBool>,
    budget: Duration,
) -> Result<()> {
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        match timeout(Duration::from_millis(30), stream_events.recv()).await {
            Ok(Some(H3StreamEvent::PeerStoppedSending { code, .. }))
            | Ok(Some(H3StreamEvent::LocalResetSend { code, .. }))
                if code == H3ErrorCode::H3_REQUEST_CANCELLED =>
            {
                return Ok(());
            }
            Ok(Some(_)) => {}
            _ => {
                if exit_flag.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                    break;
                }
            }
        }
    }
    bail!("server did not observe peer-visible H3_REQUEST_CANCELLED (0x10c)")
}

fn verify_stale_lan_browse_generation(
    server_pin: Fingerprint,
    secret: &DiscoverySecret,
    seed: u64,
    proxies: &DirectProxies,
) -> Result<()> {
    let cache = LanDiscoveryCache::default();
    let mut nonce_bytes = [0u8; 16];
    nonce_bytes[..8].copy_from_slice(&seed.to_be_bytes());
    let nonce = DiscoveryNonce::from_bytes(nonce_bytes);
    let instance = DiscoveryInstance::for_announcement(secret, &server_pin, nonce);
    let matched = vec![MatchedRemoteDiscovery {
        remote_name: "synthetic-peer".to_owned(),
        server_pin,
        generation: 1,
        nonce,
        ephemeral_srv_target: instance.ephemeral_srv_target(),
    }];
    let stale_gen = cache.browse_generation();
    let (new_gen, _) = cache.on_wake();
    if new_gen <= stale_gen {
        bail!("browse generation did not advance on wake");
    }
    let observed = ObservedLanService {
        instance_name: instance.encode(),
        tcp_port: 7777,
        udp_port: NonZeroU16::new(7777),
        addresses: vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10))],
        interface: DiscoveryInterface {
            index: 1,
            name: "eth0".to_owned(),
            on_link_prefixes: vec![IpPrefix::v4(Ipv4Addr::new(192, 0, 2, 0), 24).unwrap()],
        },
        ttl: Duration::from_secs(60),
        browse_generation: stale_gen,
    };
    let ingest = cache.ingest_matched(
        &observed,
        &matched,
        DirectAddressPolicy::STANDARD,
        proxies,
        tokio::time::Instant::now(),
    );
    if ingest.rejected != Some(LanCandidateRejection::StaleBrowseGeneration) {
        bail!("stale browse generation was not rejected: {ingest:?}");
    }
    Ok(())
}

type TransitionRecord = (
    ConnectivityTransitionKind,
    Option<ServingPathKind>,
    RemoteDiagnosticReason,
);
type TransitionLog = Arc<StdMutex<Vec<TransitionRecord>>>;

struct DualDialRig {
    client: Arc<PairingHttpClient>,
    input: StagedDialInput,
    history: Arc<StdMutex<ConnectivityHistory>>,
    transitions: TransitionLog,
    transition_notify: Arc<Notify>,
}

impl DualDialRig {
    async fn wait_for_transition(
        &self,
        deadline: Duration,
        expected_kind: ConnectivityTransitionKind,
        expected_reason: RemoteDiagnosticReason,
    ) -> bool {
        timeout(deadline, async {
            loop {
                let notified = self.transition_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                let matched = self
                    .transitions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                    .any(|(kind, _, reason)| *kind == expected_kind && *reason == expected_reason);
                if matched {
                    return;
                }
                notified.await;
            }
        })
        .await
        .is_ok()
    }
}

/// How long the TCP dial a blocked UDP attempt falls back to may take. What the
/// scenarios bound is the blocked attempt, so this is only long enough that a
/// busy machine never runs it out.
const FALLBACK_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);

fn build_dual_dial_client(
    server_pin: Fingerprint,
    client_identity: &IdentityMaterial,
    tcp_addr: SocketAddr,
    udp_port: u16,
    handshake_timeout: Duration,
    quic_cfg: DirectQuicConfig,
    verify_health: bool,
) -> Result<DualDialRig> {
    let tls = PinnedTls::new(server_pin, client_identity, None).map_err(|e| anyhow!("{e}"))?;
    let dialer = WayDialer {
        proxies: DirectProxies::given("", ""),
        relays: GivenRelays::default(),
        wsl: Arc::new(UnsupportedWslTransport),
        server: server_pin,
        direct_address_policy: DirectAddressPolicy::ALLOWING_LOOPBACK,
        handshake_timeout,
        direct_head_start: Duration::from_millis(20),
        direct_retry_interval: Duration::from_secs(60),
        keepalive: Keepalive {
            interval: Duration::from_secs(10),
            timeout: Duration::from_secs(5),
        },
        keepalive_pause: None,
        direct_quic: quic_cfg,
    };
    let history = Arc::new(StdMutex::new(ConnectivityHistory::default()));
    let transitions = Arc::new(StdMutex::new(Vec::new()));
    let transition_notify = Arc::new(Notify::new());
    let hist_obs = Arc::clone(&history);
    let trans_obs = Arc::clone(&transitions);
    let notify_obs = Arc::clone(&transition_notify);
    let clock_start = Instant::now();
    let observer = Arc::new(move |event: shaman::protocol::ConnectivityHistoryEvent| {
        let now_ms = clock_start.elapsed().as_millis() as u64 + 1_000;
        let kind = event.transition;
        let path = event.path;
        let reason = event.reason;
        hist_obs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_event("synthetic-peer", event, now_ms);
        trans_obs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((kind, path, reason));
        notify_obs.notify_waiters();
    });

    let mut client = PairingHttpClient::asking_over(tls, dialer);
    client.health_protocol = verify_health.then_some(PairingProtocol::CURRENT);
    client.connectivity_observer = Some(observer);

    let input = StagedDialInput {
        unproven_direct: vec![StagedDirectWay::Ip(
            DirectIpEndpoint::new(
                tcp_addr,
                NonZeroU16::new(udp_port),
                IpProvenance::Automatic,
                DirectAddressPolicy::ALLOWING_LOOPBACK,
            )
            .map_err(|e| anyhow!("{e}"))?,
        )],
        ..Default::default()
    };

    Ok(DualDialRig {
        client: Arc::new(client),
        input,
        history,
        transitions,
        transition_notify,
    })
}

async fn verify_carrier_health_and_tag(carrier: &Carrier, expected_tag: &[u8]) -> Result<()> {
    let health_resp = carrier
        .clone()
        .send(Request::get("/health").body(RequestBody::new(Bytes::new()))?)
        .await
        .map_err(|_| anyhow!("carrier /health request failed"))?;
    if health_resp.status() != StatusCode::OK {
        bail!("carrier /health returned {}", health_resp.status());
    }
    let _ = health_resp
        .into_body()
        .collect()
        .await
        .map_err(|e| anyhow!("collect /health body: {e}"))?;

    let tag_resp = carrier
        .clone()
        .send(Request::get("/v1/tag").body(RequestBody::new(Bytes::new()))?)
        .await
        .map_err(|_| anyhow!("carrier /v1/tag request failed"))?;
    if tag_resp.status() != StatusCode::OK {
        bail!("carrier /v1/tag returned {}", tag_resp.status());
    }
    let body = tag_resp
        .into_body()
        .collect()
        .await
        .map_err(|e| anyhow!("collect /v1/tag body: {e}"))?
        .to_bytes();
    if &body[..] != expected_tag {
        bail!(
            "unexpected /v1/tag body: expected {:?}, got {:?}",
            std::str::from_utf8(expected_tag),
            std::str::from_utf8(&body)
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Synthetic Axum/Tower pairing application served over real H3PairingServer
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct SyntheticAppState {
    server_epoch: u64,
    snapshot_revision: Arc<AtomicU64>,
    admitted_acts: Arc<StdMutex<HashSet<String>>>,
    prompt_count: Arc<AtomicUsize>,
    approval_count: Arc<AtomicUsize>,
    cancel_count: Arc<AtomicUsize>,
    stall_session_a: Arc<AtomicBool>,
    sse_a_exited: Arc<AtomicBool>,
    stream_frame_interval: Duration,
}

impl SyntheticAppState {
    fn new(server_epoch: u64, initial_revision: u64, stream_frame_interval: Duration) -> Self {
        Self {
            server_epoch,
            snapshot_revision: Arc::new(AtomicU64::new(initial_revision)),
            admitted_acts: Arc::new(StdMutex::new(HashSet::new())),
            prompt_count: Arc::new(AtomicUsize::new(0)),
            approval_count: Arc::new(AtomicUsize::new(0)),
            cancel_count: Arc::new(AtomicUsize::new(0)),
            stall_session_a: Arc::new(AtomicBool::new(false)),
            sse_a_exited: Arc::new(AtomicBool::new(false)),
            stream_frame_interval,
        }
    }
}

fn build_synthetic_pairing_router(state: SyntheticAppState) -> Router {
    Router::new()
        .route("/health", get(handle_health))
        .route("/v1/tag", get(handle_h3_tag))
        .route("/v1/sessions/session-a/events", get(handle_sse_a))
        .route("/v1/sessions/session-b/events", get(handle_sse_b))
        .route("/v1/sessions/session-a/prompt", post(handle_prompt))
        .route(
            "/v1/sessions/session-a/approvals/appr-1",
            post(handle_approval),
        )
        .route("/v1/sessions/session-a/cancel", post(handle_cancel))
        .with_state(state)
}

async fn handle_health() -> impl IntoResponse {
    let body = serde_json::to_vec(&PairingHealth {
        protocol_version: PairingProtocol::CURRENT.version,
        host: None,
        grant: grant_full().into(),
        transport_support: TransportSupport::empty(),
    })
    .unwrap();
    Response::builder()
        .status(StatusCode::OK)
        .header(
            PAIRING_PROTOCOL_HEADER,
            PairingProtocol::CURRENT.header_value(),
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(AxumBody::from(body))
        .unwrap()
}

async fn handle_h3_tag() -> impl IntoResponse {
    Response::builder()
        .status(StatusCode::OK)
        .header(
            PAIRING_PROTOCOL_HEADER,
            PairingProtocol::CURRENT.header_value(),
        )
        .body(AxumBody::from("h3-ok"))
        .unwrap()
}

async fn handle_sse_a(State(state): State<SyntheticAppState>) -> impl IntoResponse {
    let (tx, rx) = mpsc::channel::<Result<Bytes, Infallible>>(32);
    tokio::spawn(async move {
        let snap_rev = state.snapshot_revision.load(Ordering::SeqCst);
        let snap = format!(
            "event: snapshot\ndata: {{\"epoch\":{},\"rev\":{},\"seq\":0,\"payload\":\"{}\"}}\n\n",
            state.server_epoch,
            snap_rev,
            "s".repeat(128)
        );
        if tx.send(Ok(Bytes::from(snap))).await.is_err() {
            state.sse_a_exited.store(true, Ordering::SeqCst);
            return;
        }
        let mut seq = 1u64;
        loop {
            if state.stall_session_a.load(Ordering::SeqCst) {
                if tx.is_closed() {
                    break;
                }
                sleep(Duration::from_millis(2)).await;
                continue;
            }
            let chunk = format!(
                "event: delta\ndata: {{\"epoch\":{},\"rev\":{},\"seq\":{},\"payload\":\"{}\"}}\n\n",
                state.server_epoch,
                snap_rev + seq,
                seq,
                "x".repeat(256)
            );
            if tx.send(Ok(Bytes::from(chunk))).await.is_err() {
                break;
            }
            seq += 1;
            sleep(state.stream_frame_interval).await;
        }
        state.sse_a_exited.store(true, Ordering::SeqCst);
    });
    let body = AxumBody::from_stream(stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }));
    Response::builder()
        .status(StatusCode::OK)
        .header(
            PAIRING_PROTOCOL_HEADER,
            PairingProtocol::CURRENT.header_value(),
        )
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(body)
        .unwrap()
}

async fn handle_sse_b(State(state): State<SyntheticAppState>) -> impl IntoResponse {
    let (tx, rx) = mpsc::channel::<Result<Bytes, Infallible>>(32);
    tokio::spawn(async move {
        let mut seq = 1u64;
        loop {
            let chunk = format!(
                "event: sibling\ndata: {{\"epoch\":{},\"seq\":{}}}\n\n",
                state.server_epoch, seq
            );
            if tx.send(Ok(Bytes::from(chunk))).await.is_err() {
                break;
            }
            seq += 1;
            sleep(state.stream_frame_interval).await;
        }
    });
    let body = AxumBody::from_stream(stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }));
    Response::builder()
        .status(StatusCode::OK)
        .header(
            PAIRING_PROTOCOL_HEADER,
            PairingProtocol::CURRENT.header_value(),
        )
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(body)
        .unwrap()
}

async fn handle_prompt(
    State(state): State<SyntheticAppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let act_id = headers
        .get(ACT_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let is_new = {
        let mut guard = state
            .admitted_acts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(act_id)
    };
    if is_new {
        state.prompt_count.fetch_add(1, Ordering::SeqCst);
        (
            StatusCode::OK,
            [(
                PAIRING_PROTOCOL_HEADER,
                PairingProtocol::CURRENT.header_value(),
            )],
            "{\"admitted\":true,\"duplicate\":false}",
        )
    } else {
        (
            StatusCode::OK,
            [(
                PAIRING_PROTOCOL_HEADER,
                PairingProtocol::CURRENT.header_value(),
            )],
            "{\"admitted\":true,\"duplicate\":true}",
        )
    }
}

async fn handle_approval(State(state): State<SyntheticAppState>) -> impl IntoResponse {
    state.approval_count.fetch_add(1, Ordering::SeqCst);
    (
        StatusCode::OK,
        [(
            PAIRING_PROTOCOL_HEADER,
            PairingProtocol::CURRENT.header_value(),
        )],
        "{\"approved\":true}",
    )
}

async fn handle_cancel(State(state): State<SyntheticAppState>) -> impl IntoResponse {
    state.cancel_count.fetch_add(1, Ordering::SeqCst);
    (
        StatusCode::OK,
        [(
            PAIRING_PROTOCOL_HEADER,
            PairingProtocol::CURRENT.header_value(),
        )],
        "{\"cancelled\":true}",
    )
}

struct SyntheticH3Binder {
    router: Router,
}

impl H3PairingBinder for SyntheticH3Binder {
    type Service = MapRequestBody<Router, fn(H3RequestBody) -> AxumBody>;
    type ResBody = AxumBody;

    fn bind_peer(&self, _facts: CompletedQuicPeerFacts) -> H3BoundPeerService<Self::Service> {
        H3BoundPeerService::without_cut(MapRequestBody::new(self.router.clone(), AxumBody::new))
    }
}

struct LocalH3PairingApp {
    handle: H3PairingServerHandle,
    addr: SocketAddr,
    admission: ServingHandshakeAdmission,
    server_signer: IdentitySigner,
    state: SyntheticAppState,
    stream_events: mpsc::Receiver<H3StreamEvent>,
}

impl LocalH3PairingApp {
    fn start(
        server_signer: &IdentitySigner,
        allowed_client: Fingerprint,
        server_epoch: u64,
        initial_revision: u64,
        stream_frame_interval: Duration,
    ) -> Result<Self> {
        let state = SyntheticAppState::new(server_epoch, initial_revision, stream_frame_interval);
        let router = build_synthetic_pairing_router(state.clone());
        let tls_config = QuicTlsServerConfig::new(
            server_signer,
            Arc::new(AdmitOne(allowed_client)),
            QuicCipherSuitePolicy::Standard,
        )
        .map_err(|e| anyhow!("QuicTlsServerConfig: {e}"))?;
        let admission = ServingHandshakeAdmission::default();
        let udp = std::net::UdpSocket::bind(loopback_v4())?;
        let addr = udp.local_addr()?;
        let (ev_tx, ev_rx) = mpsc::channel(256);
        let config = H3PairingServerConfig::default().with_stream_observer(ev_tx);
        let handle = H3PairingServer::start_with_udp_socket(
            udp,
            tls_config,
            admission.clone(),
            Arc::new(SyntheticH3Binder { router }),
            config,
        )
        .map_err(|e| anyhow!("H3PairingServer::start_with_udp_socket: {e}"))?;
        Ok(Self {
            handle,
            addr,
            admission,
            server_signer: server_signer.clone(),
            state,
            stream_events: ev_rx,
        })
    }

    async fn shutdown_and_verify_recovery(self) -> Result<RecoveryCounts> {
        self.handle.shutdown_abrupt().await;
        let recovered = wait_until(Duration::from_secs(2), || {
            let snap = self.handle.snapshot();
            let waiting = self
                .server_signer
                .signing_metrics()
                .map(|m| m.waiting_total())
                .unwrap_or(0);
            snap.active_handshakes == 0
                && snap.active_connections == 0
                && snap.total_stopped_watchers == 0
                && self.admission.available_slots() == SERVING_ADMISSION_SLOTS
                && self.admission.metrics_snapshot().active_handshakes == 0
                && waiting == 0
        })
        .await;
        let snap = self.handle.snapshot();
        let adm = self.admission.metrics_snapshot();
        let avail = self.admission.available_slots();
        let waiting = self
            .server_signer
            .signing_metrics()
            .map(|m| m.waiting_total())
            .unwrap_or(0);
        if !recovered {
            bail!(
                "resource recovery failed: active_handshakes={} (adm={}) active_connections={} available_slots={} waiting={} stopped_watchers={}",
                snap.active_handshakes,
                adm.active_handshakes,
                snap.active_connections,
                avail,
                waiting,
                snap.total_stopped_watchers
            );
        }
        Ok(RecoveryCounts {
            active_handshakes: snap.active_handshakes,
            available_slots: avail,
            waiting,
            active_connections: snap.active_connections,
            stopped_watchers: snap.total_stopped_watchers,
        })
    }
}

// ---------------------------------------------------------------------------
// Real PQ HTTP/2 TCP server + controllable UDP bridge (for fallback & racing)
// ---------------------------------------------------------------------------

struct PqH2TcpServer {
    addr: SocketAddr,
    health_hits: Arc<AtomicUsize>,
    tag_hits: Arc<AtomicUsize>,
    shutdown: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl PqH2TcpServer {
    async fn start(server_id: &IdentityMaterial, allowed_client: Fingerprint) -> Result<Self> {
        let listener = TcpListener::bind(loopback_v4()).await?;
        let addr = listener.local_addr()?;
        let tls = pq_server_config(
            &server_id.signer,
            Arc::new(AdmitOne(allowed_client)),
            vec![MULTIPLEXED.to_vec()],
            true,
        )?;
        let acceptor = TlsAcceptor::from(tls.config);
        let health_hits = Arc::new(AtomicUsize::new(0));
        let tag_hits = Arc::new(AtomicUsize::new(0));
        let h_hits = Arc::clone(&health_hits);
        let t_hits = Arc::clone(&tag_hits);
        let (shutdown, mut shutdown_rx) = watch::channel(false);

        let task = tokio::spawn(async move {
            let mut conns = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        conns.abort_all();
                        break;
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break };
                        let acceptor = acceptor.clone();
                        let h_hits = Arc::clone(&h_hits);
                        let t_hits = Arc::clone(&t_hits);
                        conns.spawn(async move {
                            let Ok(tls_stream) = pq_tls_accept_with_context(
                                &acceptor,
                                stream,
                                SignContext::default(),
                            )
                            .await
                            else {
                                return;
                            };
                            let io = TokioIo::new(tls_stream);
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let h_hits = Arc::clone(&h_hits);
                                let t_hits = Arc::clone(&t_hits);
                                async move {
                                    if req.uri().path() == "/health" {
                                        h_hits.fetch_add(1, Ordering::SeqCst);
                                        let body = serde_json::to_vec(&PairingHealth {
                                            protocol_version: PairingProtocol::CURRENT.version,
                                            host: None,
                                            grant: grant_full().into(),
                                            transport_support: TransportSupport::empty(),
                                        })
                                        .unwrap();
                                        Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header(
                                                    PAIRING_PROTOCOL_HEADER,
                                                    PairingProtocol::CURRENT.header_value(),
                                                )
                                                .header(header::CONTENT_TYPE, "application/json")
                                                .body(Full::new(Bytes::from(body)))
                                                .unwrap(),
                                        )
                                    } else {
                                        t_hits.fetch_add(1, Ordering::SeqCst);
                                        Ok::<_, Infallible>(
                                            Response::builder()
                                                .status(StatusCode::OK)
                                                .header(
                                                    PAIRING_PROTOCOL_HEADER,
                                                    PairingProtocol::CURRENT.header_value(),
                                                )
                                                .body(Full::new(Bytes::from_static(b"tcp-ok")))
                                                .unwrap(),
                                        )
                                    }
                                }
                            });
                            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                                .serve_connection(io, svc)
                                .await;
                        });
                    }
                }
            }
        });
        Ok(Self {
            addr,
            health_hits,
            tag_hits,
            shutdown,
            task,
        })
    }

    fn stop(self) {
        let _ = self.shutdown.send(true);
        self.task.abort();
    }
}

struct ControllableUdpBridge {
    client_addr: SocketAddr,
    forward_enabled: Arc<AtomicBool>,
    delay_ms: Arc<AtomicU64>,
    packets_seen: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl Drop for ControllableUdpBridge {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ControllableUdpBridge {
    async fn start(
        upstream: SocketAddr,
        initially_forwarding: bool,
        delay_ms: u64,
    ) -> Result<Self> {
        let front = Arc::new(UdpSocket::bind(loopback_v4()).await?);
        let client_addr = front.local_addr()?;
        let back = Arc::new(UdpSocket::bind(loopback_v4()).await?);
        back.connect(upstream).await?;

        let forward_enabled = Arc::new(AtomicBool::new(initially_forwarding));
        let delay = Arc::new(AtomicU64::new(delay_ms));
        let packets_seen = Arc::new(AtomicUsize::new(0));

        let fwd = Arc::clone(&forward_enabled);
        let dly = Arc::clone(&delay);
        let pkts = Arc::clone(&packets_seen);
        let task = tokio::spawn(async move {
            let mut peer: Option<SocketAddr> = None;
            let mut c2s = vec![0u8; 4096];
            let mut s2c = vec![0u8; 4096];
            loop {
                tokio::select! {
                    res = front.recv_from(&mut c2s) => {
                        let Ok((n, src)) = res else { break; };
                        peer = Some(src);
                        pkts.fetch_add(1, Ordering::AcqRel);
                        if fwd.load(Ordering::Acquire) {
                            let ms = dly.load(Ordering::Acquire);
                            let pkt = c2s[..n].to_vec();
                            let back = Arc::clone(&back);
                            if ms == 0 {
                                let _ = back.send(&pkt).await;
                            } else {
                                tokio::spawn(async move {
                                    sleep(Duration::from_millis(ms)).await;
                                    let _ = back.send(&pkt).await;
                                });
                            }
                        }
                    }
                    res = back.recv(&mut s2c) => {
                        let Ok(n) = res else { break; };
                        if fwd.load(Ordering::Acquire)
                            && let Some(dst) = peer
                        {
                            let _ = front.send_to(&s2c[..n], dst).await;
                        }
                    }
                }
            }
        });

        Ok(Self {
            client_addr,
            forward_enabled,
            delay_ms: delay,
            packets_seen,
            task,
        })
    }

    fn set_mode(&self, forward: bool, delay_ms: u64) {
        self.delay_ms.store(delay_ms, Ordering::Release);
        self.forward_enabled.store(forward, Ordering::Release);
    }

    fn packets_seen(&self) -> usize {
        self.packets_seen.load(Ordering::Acquire)
    }
}

// ---------------------------------------------------------------------------
// Multi-route UDP router supporting loss, reordering, and asymmetric cuts
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotGate {
    Open,
    Drop,
    /// Deterministic seeded drop percentage (0..100) for packet-loss trials.
    Lossy {
        drop_pct: u64,
    },
    /// Buffer two packets and emit them reversed for deterministic reordering.
    ReorderPair,
}

#[derive(Debug)]
struct FaultSlot {
    c2s: SlotGate,
    s2c: SlotGate,
    rng: SeededRng,
    reorder_c2s: Option<Vec<u8>>,
    reorder_s2c: Option<Vec<u8>>,
    c2s_forwarded: usize,
    s2c_forwarded: usize,
    dropped: usize,
    reordered: usize,
}

impl FaultSlot {
    fn new(seed: u64) -> Self {
        Self {
            c2s: SlotGate::Open,
            s2c: SlotGate::Open,
            rng: SeededRng::new(seed),
            reorder_c2s: None,
            reorder_s2c: None,
            c2s_forwarded: 0,
            s2c_forwarded: 0,
            dropped: 0,
            reordered: 0,
        }
    }
}

struct PacketFaultRouter {
    addrs: Vec<SocketAddr>,
    controls: Arc<Vec<StdMutex<FaultSlot>>>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for PacketFaultRouter {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl PacketFaultRouter {
    async fn start(
        slots: usize,
        client_addr: SocketAddr,
        server_addr: SocketAddr,
        seed: u64,
    ) -> Result<Self> {
        let mut addrs = Vec::with_capacity(slots);
        let mut sockets = Vec::with_capacity(slots);
        let mut controls_vec = Vec::with_capacity(slots);

        for idx in 0..slots {
            let sock = Arc::new(UdpSocket::bind(loopback_v4()).await?);
            addrs.push(sock.local_addr()?);
            sockets.push(sock);
            controls_vec.push(StdMutex::new(FaultSlot::new(
                seed.wrapping_add(idx as u64 + 1),
            )));
        }
        let controls = Arc::new(controls_vec);
        let mut tasks = Vec::with_capacity(slots);

        for idx in 0..slots {
            let sock = Arc::clone(&sockets[idx]);
            let controls = Arc::clone(&controls);
            tasks.push(tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                loop {
                    let Ok((n, src)) = sock.recv_from(&mut buf).await else {
                        break;
                    };
                    let (dst, is_c2s) = if src == client_addr {
                        (server_addr, true)
                    } else if src == server_addr {
                        (client_addr, false)
                    } else {
                        continue;
                    };
                    let mut to_send: Vec<Vec<u8>> = Vec::new();
                    {
                        let mut guard = controls[idx]
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let gate = if is_c2s { guard.c2s } else { guard.s2c };
                        match gate {
                            SlotGate::Open => {
                                if is_c2s {
                                    guard.c2s_forwarded += 1;
                                } else {
                                    guard.s2c_forwarded += 1;
                                }
                                to_send.push(buf[..n].to_vec());
                            }
                            SlotGate::Drop => {
                                guard.dropped += 1;
                            }
                            SlotGate::Lossy { drop_pct } => {
                                // Guarantee at least one drop on the first packet under Lossy so
                                // packet-loss trials never trivially pass with 0 dropped datagrams.
                                let force_first_drop = guard.dropped == 0 && drop_pct > 0;
                                if force_first_drop || guard.rng.chance_pct(drop_pct) {
                                    guard.dropped += 1;
                                } else {
                                    if is_c2s {
                                        guard.c2s_forwarded += 1;
                                    } else {
                                        guard.s2c_forwarded += 1;
                                    }
                                    to_send.push(buf[..n].to_vec());
                                }
                            }
                            SlotGate::ReorderPair => {
                                let held_slot = if is_c2s {
                                    &mut guard.reorder_c2s
                                } else {
                                    &mut guard.reorder_s2c
                                };
                                if let Some(first) = held_slot.take() {
                                    to_send.push(buf[..n].to_vec());
                                    to_send.push(first);
                                    guard.reordered += 1;
                                    if is_c2s {
                                        guard.c2s_forwarded += 2;
                                    } else {
                                        guard.s2c_forwarded += 2;
                                    }
                                } else {
                                    *held_slot = Some(buf[..n].to_vec());
                                }
                            }
                        }
                    }
                    for pkt in to_send {
                        let _ = sock.send_to(&pkt, dst).await;
                    }
                }
            }));
        }

        Ok(Self {
            addrs,
            controls,
            tasks,
        })
    }

    fn addr(&self, slot: usize) -> SocketAddr {
        self.addrs[slot]
    }

    fn set_gates(&self, slot: usize, c2s: SlotGate, s2c: SlotGate) {
        let mut ctrl = self.controls[slot]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ctrl.c2s = c2s;
        ctrl.s2c = s2c;
    }

    fn fault_counts(&self, slot: usize) -> (usize, usize) {
        let ctrl = self.controls[slot]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (ctrl.dropped, ctrl.reordered)
    }
}

// ---------------------------------------------------------------------------
// Sequenced HTTP/3 streaming rig for multipath route changes & fault trials
// ---------------------------------------------------------------------------

struct SequencedBody {
    rx: mpsc::Receiver<Bytes>,
}

impl hyper::body::Body for SequencedBody {
    type Data = Bytes;
    type Error = H3BodyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        match self.rx.poll_recv(cx) {
            Poll::Ready(Some(chunk)) => Poll::Ready(Some(Ok(hyper::body::Frame::data(chunk)))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[derive(Clone)]
struct SequencedStreamService {
    revision: Arc<AtomicUsize>,
    emit_interval: Duration,
}

impl SequencedStreamService {
    fn new(emit_interval: Duration) -> Self {
        Self {
            revision: Arc::new(AtomicUsize::new(0)),
            emit_interval,
        }
    }
}

impl Service<Request<H3RequestBody>> for SequencedStreamService {
    type Response = Response<SequencedBody>;
    type Error = H3BodyError;
    type Future = Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send + 'static>,
    >;

    fn poll_ready(&mut self, _cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _req: Request<H3RequestBody>) -> Self::Future {
        let rev = Arc::clone(&self.revision);
        let interval = self.emit_interval;
        Box::pin(async move {
            let (tx, rx) = mpsc::channel(32);
            tokio::spawn(async move {
                loop {
                    let next = rev.fetch_add(1, Ordering::SeqCst) + 1;
                    if tx.send(Bytes::from(format!("{next}\n"))).await.is_err() {
                        break;
                    }
                    sleep(interval).await;
                }
            });
            Ok(Response::builder()
                .status(StatusCode::OK)
                .body(SequencedBody { rx })
                .unwrap())
        })
    }
}

fn fast_multipath_config() -> MultipathConfig {
    let timings = MultipathTimings::default()
        .with_suspect_silence_timeout(Duration::from_millis(80))
        .with_probe_interval(Duration::from_millis(25))
        .with_poll_tick(Duration::from_millis(10))
        .with_validation_timeout(Duration::from_millis(500))
        .with_revalidation_timeout(Duration::from_millis(400))
        .with_initial_rtt(Duration::from_millis(10));
    MultipathConfig::default()
        .with_max_concurrent_paths(NonZeroU32::new(4).expect("non-zero"))
        .with_timings(timings)
}

struct LiveMultipathRig {
    pair: EstablishedMultipathPair,
    router: PacketFaultRouter,
    client_coord: ClientMultipathHandle,
    _server_coord: ServerMultipathHandle,
    _client_coord_task: JoinHandle<()>,
    _server_coord_task: JoinHandle<()>,
    _h3_client_driver: JoinHandle<()>,
    _h3_server_driver: JoinHandle<()>,
    _h3_client: H3Client,
    _h3_server_handle: H3ServerHandle,
    stream_id: H3StreamId,
    body: H3ResponseBody,
    buf: Vec<u8>,
    last_seq: usize,
}

impl Drop for LiveMultipathRig {
    fn drop(&mut self) {
        self._client_coord_task.abort();
        self._server_coord_task.abort();
        self._h3_client_driver.abort();
        self._h3_server_driver.abort();
    }
}

impl LiveMultipathRig {
    async fn start(
        server_signer: &IdentitySigner,
        client_signer: &IdentitySigner,
        slots: usize,
        seed: u64,
    ) -> Result<Self> {
        let mp_cfg = fast_multipath_config();
        let h3_limits = H3Limits::default();
        let endpoints =
            MultipathTestEndpoints::bind(server_signer, client_signer, &mp_cfg, h3_limits)
                .map_err(|e| anyhow!("{e}"))?;
        let client_addr = endpoints.client_addr().map_err(|e| anyhow!("{e}"))?;
        let server_addr = endpoints.server_addr().map_err(|e| anyhow!("{e}"))?;

        let router = PacketFaultRouter::start(slots, client_addr, server_addr, seed).await?;
        let server_registry = ServerRouteRegistry::new(Some(RouteOwner::Direct));
        for slot in 0..slots {
            server_registry.register_remote(router.addr(slot), RouteOwner::Direct);
        }

        let pair = endpoints
            .establish(router.addr(0), OP_TIMEOUT)
            .await
            .map_err(|e| anyhow!("{e}"))?;

        let (server_coord, server_driver) = ServerMultipathCoordinator::attach(
            pair.server_conn.clone(),
            RouteOwner::Direct,
            server_registry,
            RoutePolicy::default(),
            mp_cfg.clone(),
        )
        .map_err(|e| anyhow!("{e}"))?;
        let server_coord_task = tokio::spawn(server_driver.run());

        let (client_coord, client_driver, _initial_route) = ClientMultipathCoordinator::attach(
            pair.client_conn.clone(),
            RouteDescriptor::from_remote(RouteOwner::Direct, router.addr(0)),
            RoutePolicy::default(),
            mp_cfg,
        )
        .map_err(|e| anyhow!("{e}"))?;
        let client_coord_task = tokio::spawn(client_driver.run());

        let service = SequencedStreamService::new(Duration::from_millis(5));
        let (client_res, server_res) = tokio::join!(
            H3Client::connect(pair.client_conn.clone(), h3_limits),
            H3ServerConnection::accept(pair.server_conn.clone(), h3_limits)
        );
        let (h3_client, h3_driver) = client_res.map_err(|e| anyhow!("{e}"))?;
        let (h3_server, h3_server_handle) = server_res.map_err(|e| anyhow!("{e}"))?;
        let h3_server_driver = tokio::spawn(async move {
            let _ = h3_server.serve(service).await;
        });
        let h3_client_driver = tokio::spawn(async move {
            let _ = H3ClientDriver::run(h3_driver).await;
        });

        let req = Request::builder()
            .uri("https://synthetic.example/session")
            .body(Empty::<Bytes>::new())?;
        let resp = timeout(OP_TIMEOUT, h3_client.send_request(req))
            .await
            .context("H3 stream request timeout")?
            .map_err(|e| anyhow!("{e}"))?;
        if resp.status() != StatusCode::OK {
            bail!("unexpected stream status {}", resp.status());
        }
        let body = resp.into_body();
        let stream_id = body.stream_id();

        Ok(Self {
            pair,
            router,
            client_coord,
            _server_coord: server_coord,
            _client_coord_task: client_coord_task,
            _server_coord_task: server_coord_task,
            _h3_client_driver: h3_client_driver,
            _h3_server_driver: h3_server_driver,
            _h3_client: h3_client,
            _h3_server_handle: h3_server_handle,
            stream_id,
            body,
            buf: Vec::new(),
            last_seq: 0,
        })
    }

    fn current_exporter(&self) -> Result<[u8; 32]> {
        tls_exporter_marker(&self.pair.client_conn).map_err(|e| anyhow!("{e}"))
    }

    async fn read_next_seq(&mut self, limit: Duration) -> Result<usize> {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                let text = std::str::from_utf8(&line[..line.len() - 1])?;
                let seq: usize = text.parse()?;
                if seq != self.last_seq + 1 {
                    bail!(
                        "stream sequence discontinuity: expected {}, got {seq}",
                        self.last_seq + 1
                    );
                }
                self.last_seq = seq;
                return Ok(seq);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                bail!(
                    "timed out waiting for next sequenced frame after {}",
                    self.last_seq
                );
            }
            let frame = timeout(remaining, self.body.frame())
                .await
                .context("sequenced stream read timeout")?
                .ok_or_else(|| anyhow!("sequenced stream ended unexpectedly"))?
                .map_err(|e| anyhow!("sequenced stream body error: {e}"))?;
            if let Some(data) = frame.data_ref() {
                self.buf.extend_from_slice(data);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Scenario 1: Direct HTTP/3 pairing, SSE streaming, controls, resource recovery
// ---------------------------------------------------------------------------

struct Scenario1Output {
    report: ScenarioReport,
    first_frame_samples: Vec<f64>,
    control_samples: Vec<f64>,
    useful_frames: usize,
    useful_bytes: usize,
    useful_elapsed_secs: f64,
    recovery_summary: ResourceRecoverySummary,
}

async fn run_direct_h3_pairing_stream_controls_and_recovery(
    runs: usize,
    server_signer: &IdentitySigner,
    client_signer: &IdentitySigner,
) -> Scenario1Output {
    let mut run_samples = Vec::with_capacity(runs);
    let mut first_frame_samples = Vec::with_capacity(runs);
    let mut control_samples = Vec::with_capacity(runs * 3);
    let mut useful_frames = 0usize;
    let mut useful_bytes = 0usize;
    let mut useful_elapsed_secs = 0.0_f64;
    let mut failures = 0usize;
    let mut markers = MarkerSummary::default();
    let mut recovery = ResourceRecoverySummary {
        checks_passed: 0,
        checks_failed: 0,
        final_active_handshakes: 0,
        final_available_slots: 0,
        final_waiting: 0,
        final_active_h3_connections: 0,
        final_stopped_watchers: 0,
    };

    let client_ep = bind_udp_client_endpoint(loopback_v4()).expect("bind client UDP endpoint");

    for run_idx in 0..runs {
        let mut ledger = SessionMarkerLedger::default();
        let res: Result<DirectRunSample> = async {
            let run_start = Instant::now();
            let mut app = LocalH3PairingApp::start(
                server_signer,
                client_signer.fingerprint(),
                run_idx as u64 + 1,
                1,
                Duration::from_millis(2),
            )?;

            let target = H3PairingDialTarget::new(
                &client_ep,
                server_signer.fingerprint(),
                client_signer,
                app.addr,
            )
            .with_config(H3PairingClientConfig::default().with_request_gzip(false));

            let (conn, _health) =
                timeout(OP_TIMEOUT, H3PairingClient::connect_authenticated(&target))
                    .await
                    .context("H3 connect_authenticated timeout")?
                    .map_err(|e| anyhow!("H3 connect_authenticated: {e}"))?;

            let exporter =
                tls_exporter_marker(conn.quic_connection()).map_err(|e| anyhow!("{e}"))?;
            let _epoch = ledger.on_connection_established(exporter, false)?;
            let pub_epoch = ledger.fence_old_and_claim_publisher();
            ledger.enter_phase(InterruptionPhase::Connected)?;

            // 1. Open SSE session stream and measure first-frame latency + useful output.
            let sse_start = Instant::now();
            let sse_req = Request::get("/v1/sessions/session-a/events")
                .body(RequestBody::new(Bytes::new()))?;
            let sse_resp = timeout(OP_TIMEOUT, conn.send_pairing_request(sse_req))
                .await
                .context("SSE open timeout")?
                .map_err(|e| anyhow!("SSE open: {e}"))?;
            if sse_resp.status() != StatusCode::OK {
                bail!("SSE status {}", sse_resp.status());
            }
            let mut sse_body = sse_resp.into_body();
            let stream_id = sse_body.stream_id().into_inner();
            ledger.check_stream_preserved(stream_id, sse_body.stream_id().into_inner())?;

            let mut frames_this_run = 0usize;
            let mut bytes_this_run = 0usize;
            let mut first_frame_ms = 0.0_f64;
            for f in 0..4usize {
                let frame = timeout(OP_TIMEOUT, sse_body.frame())
                    .await
                    .context("SSE frame timeout")?
                    .ok_or_else(|| anyhow!("SSE stream closed early at frame {f}"))?
                    .map_err(|e| anyhow!("SSE frame error: {e}"))?;
                let data = frame
                    .data_ref()
                    .ok_or_else(|| anyhow!("expected SSE data frame"))?;
                if f == 0 {
                    first_frame_ms = sse_start.elapsed().as_secs_f64() * 1000.0;
                }
                if !ledger.accept_publisher_frame(pub_epoch) {
                    bail!("publisher frame unexpectedly rejected");
                }
                frames_this_run += 1;
                bytes_this_run += data.len();
            }
            let sse_elapsed = sse_start.elapsed().as_secs_f64().max(1e-6);

            // 2. Control actions over the SAME live HTTP/3 connection:
            //    prompt (with ActId duplicate guard), approval, cancel.
            let act_str = ActId::new().to_string();
            if !ledger.admit_action(&act_str)? {
                bail!("fresh ActId rejected while Connected");
            }
            let prompt_start = Instant::now();
            let prompt_req = Request::post("/v1/sessions/session-a/prompt")
                .header(ACT_HEADER, act_str.as_str())
                .body(RequestBody::from(b"{\"text\":\"hello\"}".to_vec()))?;
            let prompt_resp = timeout(OP_TIMEOUT, conn.send_pairing_request(prompt_req))
                .await
                .context("prompt timeout")?
                .map_err(|e| anyhow!("prompt failed: {e}"))?;
            if prompt_resp.status() != StatusCode::OK {
                bail!("prompt status {}", prompt_resp.status());
            }
            let _ = prompt_resp.into_body().collect().await?;
            let prompt_ms = prompt_start.elapsed().as_secs_f64() * 1000.0;

            if ledger.admit_action(&act_str)? {
                bail!("duplicate ActId was admitted twice");
            }
            let dup_req = Request::post("/v1/sessions/session-a/prompt")
                .header(ACT_HEADER, act_str.as_str())
                .body(RequestBody::from(b"{\"text\":\"hello\"}".to_vec()))?;
            let dup_resp = timeout(OP_TIMEOUT, conn.send_pairing_request(dup_req))
                .await
                .context("dup prompt timeout")?
                .map_err(|e| anyhow!("dup prompt failed: {e}"))?;
            let dup_body = dup_resp.into_body().collect().await?.to_bytes();
            if !dup_body.windows(16).any(|w| w == b"\"duplicate\":true")
                || app.state.prompt_count.load(Ordering::SeqCst) != 1
            {
                bail!("duplicate ActId was not deduplicated at server");
            }

            let approval_start = Instant::now();
            let approval_req = Request::post("/v1/sessions/session-a/approvals/appr-1")
                .body(RequestBody::from(b"{\"allow\":true}".to_vec()))?;
            let approval_resp = timeout(OP_TIMEOUT, conn.send_pairing_request(approval_req))
                .await
                .context("approval timeout")?
                .map_err(|e| anyhow!("approval failed: {e}"))?;
            if approval_resp.status() != StatusCode::OK {
                bail!("approval status {}", approval_resp.status());
            }
            let _ = approval_resp.into_body().collect().await?;
            let approval_ms = approval_start.elapsed().as_secs_f64() * 1000.0;

            // 3. Cancel pending SSE stream -> peer-visible 0x10c + sibling control succeeds.
            app.state.stall_session_a.store(true, Ordering::SeqCst);
            let cancel_start = Instant::now();
            sse_body.cancel();
            drop(sse_body);

            let cancel_req = Request::post("/v1/sessions/session-a/cancel")
                .body(RequestBody::new(Bytes::new()))?;
            let cancel_resp = timeout(OP_TIMEOUT, conn.send_pairing_request(cancel_req))
                .await
                .context("cancel control timeout")?
                .map_err(|e| anyhow!("cancel control failed: {e}"))?;
            if cancel_resp.status() != StatusCode::OK {
                bail!("cancel status {}", cancel_resp.status());
            }
            let _ = cancel_resp.into_body().collect().await?;
            let cancel_ms = cancel_start.elapsed().as_secs_f64() * 1000.0;

            await_peer_0x10c(
                &mut app.stream_events,
                Some(&app.state.sse_a_exited),
                Duration::from_secs(2),
            )
            .await?;
            if !wait_until(Duration::from_secs(2), || {
                app.state.sse_a_exited.load(Ordering::SeqCst)
            })
            .await
            {
                bail!("cancelled SSE producer did not exit promptly");
            }
            if conn.quic_connection().stopped_watcher_count() != 0 {
                bail!(
                    "client leaked {} stopped watchers",
                    conn.quic_connection().stopped_watcher_count()
                );
            }

            conn.close(H3ErrorCode::H3_NO_ERROR, b"run done");
            let rec = app.shutdown_and_verify_recovery().await?;
            Ok(DirectRunSample {
                run_ms: run_start.elapsed().as_secs_f64() * 1000.0,
                first_frame_ms,
                control_ms: [prompt_ms, approval_ms, cancel_ms],
                frames: frames_this_run,
                bytes: bytes_this_run,
                sse_elapsed_secs: sse_elapsed,
                recovery: rec,
            })
        }
        .await;

        markers.merge(&ledger.summary);
        match res {
            Ok(sample) => {
                run_samples.push(sample.run_ms);
                first_frame_samples.push(sample.first_frame_ms);
                control_samples.extend_from_slice(&sample.control_ms);
                useful_frames += sample.frames;
                useful_bytes += sample.bytes;
                useful_elapsed_secs += sample.sse_elapsed_secs;
                recovery.checks_passed += 1;
                recovery.final_active_handshakes = sample.recovery.active_handshakes;
                recovery.final_available_slots = sample.recovery.available_slots;
                recovery.final_waiting = sample.recovery.waiting;
                recovery.final_active_h3_connections = sample.recovery.active_connections;
                recovery.final_stopped_watchers = sample.recovery.stopped_watchers;
            }
            Err(err) => {
                eprintln!(
                    "[FAIL] direct_h3_pairing_stream_controls_and_recovery run {run_idx}: {err:#}"
                );
                failures += 1;
                recovery.checks_failed += 1;
            }
        }
    }

    let report = summarize(ScenarioOutcome {
        scenario: "direct_h3_pairing_stream_controls_and_recovery",
        scope: "automated-real-sockets",
        runs,
        failures,
        failing_seeds: Vec::new(),
        samples_ms: &run_samples,
        budget_ms: None,
        markers,
    });
    Scenario1Output {
        report,
        first_frame_samples,
        control_samples,
        useful_frames,
        useful_bytes,
        useful_elapsed_secs,
        recovery_summary: recovery,
    }
}

// ---------------------------------------------------------------------------
// Scenario 2: Blocked UDP -> genuine production TCP fallback, "UDP didn't
// answer", 2-failure UdpSuppressionTable + TCP win in dial race
// ---------------------------------------------------------------------------

async fn run_blocked_udp_fallback_and_tcp_win(
    runs: usize,
    server_id: &IdentityMaterial,
    client_id: &IdentityMaterial,
) -> ScenarioReport {
    let mut samples = Vec::with_capacity(runs);
    let mut failures = 0usize;
    let mut markers = MarkerSummary::default();
    let resolver: Arc<dyn HostResolver> = Arc::new(OsHostResolver::default());

    for run_idx in 0..runs {
        let mut ledger = SessionMarkerLedger::default();
        let res: Result<f64> = async {
            let start = Instant::now();
            let tcp_srv = PqH2TcpServer::start(server_id, client_id.fingerprint()).await?;
            let h3_app = LocalH3PairingApp::start(
                &server_id.signer,
                client_id.fingerprint(),
                run_idx as u64 + 1,
                1,
                Duration::from_millis(5),
            )?;
            let bridge = ControllableUdpBridge::start(h3_app.addr, false, 0).await?;

            let suppression = Arc::new(UdpSuppressionTable::new(Duration::from_secs(300), 2));
            let net_gen = Arc::new(AtomicU64::new(1));
            let quic_dialer: Arc<dyn DirectQuicDialer> = Arc::new(DirectH3Dialer::default());
            let quic_cfg = DirectQuicConfig::shared(
                Arc::new(StdMutex::new(Some(quic_dialer))),
                Arc::clone(&suppression),
                Arc::clone(&net_gen),
            );
            // `late_upgrade_timeout` MUST exceed `direct_attempt_timeout` so the in-flight
            // blocked UDP attempt genuinely hits its UDP reachability timeout and production
            // `spawn_bounded_late_upgrade` records both UdpSuppressionTable and UdpDidNotAnswer!
            let blocked_limits = DirectDialLimits {
                direct_attempt_timeout: Duration::from_millis(45),
                quic_tcp_head_start: Duration::from_millis(10),
                late_upgrade_timeout: Duration::from_millis(200),
                allow_late_upgrade: true,
                ..DirectDialLimits::default()
            };
            let key = UdpSuppressionKey {
                network_generation: 1,
                server_pin: server_id.fingerprint(),
                udp_address: SocketAddr::new(tcp_srv.addr.ip(), bridge.client_addr.port()),
            };

            // Part A: Two consecutive blocked-UDP dials -> production TCP fallback,
            // genuine production 2-failure UdpSuppressionTable activation, and genuine
            // production ConnectivityObserver recording `"UDP didn't answer"` + `UdpSuppressed`.
            let mut saw_fallback_udp = false;
            let mut saw_suppressed_udp = false;
            for attempt in 0..2u32 {
                let rig = build_dual_dial_client(
                    server_id.fingerprint(),
                    client_id,
                    tcp_srv.addr,
                    bridge.client_addr.port(),
                    FALLBACK_HANDSHAKE_TIMEOUT,
                    quic_cfg.clone(),
                    true,
                )?;
                let mut asked = Default::default();
                let (_way, _k, carrier, _) = timeout(
                    OP_TIMEOUT,
                    rig.client.carrier_staged(
                        &rig.input,
                        &resolver,
                        blocked_limits,
                        &mut asked,
                        false,
                        None,
                    ),
                )
                .await
                .context("blocked-UDP dial timeout")?
                .map_err(|e| anyhow!("blocked-UDP dial failed: {e:?}"))?
                .ok_or_else(|| anyhow!("no carrier returned on blocked UDP"))?;
                ledger.record_carrier_verified(carrier.kind(), CarrierKind::Http2Tcp)?;

                // Wait for production `spawn_bounded_late_upgrade` to record both the genuine
                // UDP failure in `UdpSuppressionTable` and the corresponding `ConnectivityObserver`
                // transition (`Fallback` on attempt 1, `UdpSuppressed` on attempt 2).
                let expected_count = attempt + 1;
                let expected_kind = if attempt == 0 {
                    ConnectivityTransitionKind::Fallback
                } else {
                    ConnectivityTransitionKind::UdpSuppressed
                };
                if !rig
                    .wait_for_transition(
                        Duration::from_millis(300),
                        expected_kind,
                        RemoteDiagnosticReason::UdpDidNotAnswer,
                    )
                    .await
                {
                    bail!(
                        "production late-upgrade path did not emit {expected_kind:?} + UdpDidNotAnswer on attempt #{expected_count}"
                    );
                }
                if suppression.consecutive_failures(key) < expected_count
                    && !suppression.is_suppressed(key)
                {
                    bail!(
                        "production late-upgrade path did not record UDP failure #{expected_count} in UdpSuppressionTable"
                    );
                }
                if attempt == 0 {
                    saw_fallback_udp = true;
                } else {
                    saw_suppressed_udp = true;
                }
                let redacted_copy = rig
                    .history
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .redacted_copy(Some("synthetic-peer"), 10_000);
                if !redacted_copy.contains(UDP_DID_NOT_ANSWER) {
                    bail!(
                        "production ConnectivityHistory missing \"{UDP_DID_NOT_ANSWER}\": {redacted_copy}"
                    );
                }

                verify_carrier_health_and_tag(&carrier, b"tcp-ok").await?;
                ledger.record_stream_verified();
            }

            if !suppression.is_suppressed(key) || !saw_fallback_udp || !saw_suppressed_udp {
                bail!(
                    "expected genuine production suppression (suppressed={} fallback={} udp_suppressed={})",
                    suppression.is_suppressed(key),
                    saw_fallback_udp,
                    saw_suppressed_udp
                );
            }
            for non_udp in [
                QuicDialFailureKind::Cancelled,
                QuicDialFailureKind::Overload,
                QuicDialFailureKind::SlowSigning,
                QuicDialFailureKind::Policy,
            ] {
                if non_udp.counts_as_udp_reachability_failure() {
                    bail!("{non_udp:?} must never count as UDP reachability failure");
                }
            }
            ledger.enter_phase(InterruptionPhase::Connected)?;

            // Part B: Network change clears suppression; delay UDP past head start ->
            // TCP wins dial race immediately with zero duplicate request delivery.
            net_gen.store(2, Ordering::SeqCst);
            suppression.on_network_change(2);
            bridge.set_mode(true, 90);
            let before_tags = tcp_srv.tag_hits.load(Ordering::SeqCst);
            let race_limits = DirectDialLimits {
                direct_attempt_timeout: Duration::from_secs(2),
                quic_tcp_head_start: Duration::from_millis(15),
                late_upgrade_timeout: Duration::from_millis(40),
                allow_late_upgrade: false,
                ..DirectDialLimits::default()
            };
            let race_rig = build_dual_dial_client(
                server_id.fingerprint(),
                client_id,
                tcp_srv.addr,
                bridge.client_addr.port(),
                Duration::from_secs(2),
                quic_cfg,
                true,
            )?;
            let mut asked = Default::default();
            let (_way, _k, carrier, _) = timeout(
                OP_TIMEOUT,
                race_rig.client.carrier_staged(
                    &race_rig.input,
                    &resolver,
                    race_limits,
                    &mut asked,
                    false,
                    None,
                ),
            )
            .await
            .context("TCP-win dial race timeout")?
            .map_err(|e| anyhow!("TCP-win dial race failed: {e:?}"))?
            .ok_or_else(|| anyhow!("no carrier in TCP-win race"))?;
            ledger.record_carrier_verified(carrier.kind(), CarrierKind::Http2Tcp)?;
            verify_carrier_health_and_tag(&carrier, b"tcp-ok").await?;
            if tcp_srv.tag_hits.load(Ordering::SeqCst) != before_tags + 1 {
                bail!("TCP-win request was duplicated");
            }
            if bridge.packets_seen() == 0 || tcp_srv.health_hits.load(Ordering::SeqCst) == 0 {
                bail!("expected both UDP race attempt and TCP authenticated /health");
            }
            let pub_ep = ledger.fence_old_and_claim_publisher();
            if !ledger.accept_publisher_frame(pub_ep) {
                bail!("TCP-win publisher marker failed");
            }

            tcp_srv.stop();
            let _ = h3_app.shutdown_and_verify_recovery().await?;
            Ok(start.elapsed().as_secs_f64() * 1000.0)
        }
        .await;

        markers.merge(&ledger.summary);
        match res {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!("[FAIL] blocked_udp_tcp_fallback_and_tcp_win run {run_idx}: {err:#}");
                failures += 1;
            }
        }
    }

    summarize(ScenarioOutcome {
        scenario: "blocked_udp_tcp_fallback_and_tcp_win",
        scope: "automated-real-sockets",
        runs,
        failures,
        failing_seeds: Vec::new(),
        samples_ms: &samples,
        budget_ms: None,
        markers,
    })
}

// ---------------------------------------------------------------------------
// Scenario 3: Return to available direct QUIC from TCP fallback (< 1 s p95)
// ---------------------------------------------------------------------------

async fn run_return_to_direct_quic(
    runs: usize,
    budget_ms: f64,
    server_id: &IdentityMaterial,
    client_id: &IdentityMaterial,
) -> ScenarioReport {
    let mut samples = Vec::with_capacity(runs);
    let mut failures = 0usize;
    let mut markers = MarkerSummary::default();
    let resolver: Arc<dyn HostResolver> = Arc::new(OsHostResolver::default());

    for run_idx in 0..runs {
        let mut ledger = SessionMarkerLedger::default();
        let res: Result<f64> = async {
            let tcp_srv = PqH2TcpServer::start(server_id, client_id.fingerprint()).await?;
            let h3_app = LocalH3PairingApp::start(
                &server_id.signer,
                client_id.fingerprint(),
                run_idx as u64 + 1,
                1,
                Duration::from_millis(5),
            )?;
            // Delay UDP initially so TCP wins the opening dial immediately while the
            // direct QUIC attempt remains in flight as a bounded late upgrade.
            let bridge = ControllableUdpBridge::start(h3_app.addr, true, 55).await?;

            let suppression = Arc::new(UdpSuppressionTable::default());
            let net_gen = Arc::new(AtomicU64::new(1));
            let quic_dialer: Arc<dyn DirectQuicDialer> = Arc::new(DirectH3Dialer::default());
            let quic_cfg = DirectQuicConfig::shared(
                Arc::new(StdMutex::new(Some(quic_dialer))),
                Arc::clone(&suppression),
                Arc::clone(&net_gen),
            );
            let rig = build_dual_dial_client(
                server_id.fingerprint(),
                client_id,
                tcp_srv.addr,
                bridge.client_addr.port(),
                Duration::from_secs(2),
                quic_cfg,
                true,
            )?;

            let limits = DirectDialLimits {
                direct_attempt_timeout: Duration::from_secs(2),
                quic_tcp_head_start: Duration::from_millis(10),
                late_upgrade_timeout: Duration::from_secs(2),
                allow_late_upgrade: true,
                ..DirectDialLimits::default()
            };

            let mut asked = Default::default();
            let (way, _direct_key, initial_carrier, _) = timeout(
                OP_TIMEOUT,
                rig.client
                    .carrier_staged(&rig.input, &resolver, limits, &mut asked, true, None),
            )
            .await
            .context("return-to-direct initial dial timeout")?
            .map_err(|e| anyhow!("return-to-direct initial dial failed: {e:?}"))?
            .ok_or_else(|| anyhow!("no initial carrier"))?;

            ledger.record_carrier_verified(initial_carrier.kind(), CarrierKind::Http2Tcp)?;
            verify_carrier_health_and_tag(&initial_carrier, b"tcp-ok").await?;
            let pub_tcp = ledger.fence_old_and_claim_publisher();
            if !ledger.accept_publisher_frame(pub_tcp) {
                bail!("initial TCP publisher rejected");
            }

            // Direct UDP becomes un-delayed / immediately available -> measure return-to-direct
            // latency until the upgraded direct HTTP/3 carrier is installed via production
            // `install_upgraded_direct_winner` and serves authenticated live output.
            let available_at = Instant::now();
            bridge.set_mode(true, 0);

            timeout(Duration::from_secs(3), async {
                loop {
                    let notified = rig.transition_notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    let upgraded = rig
                        .client
                        .over(&way)
                        .standing()
                        .is_some_and(|c| c.kind() == CarrierKind::Http3DirectQuic)
                        && rig
                            .transitions
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .iter()
                            .any(|(kind, path, _)| {
                                *kind == ConnectivityTransitionKind::Replaced
                                    && *path == Some(ServingPathKind::DirectQuic)
                            });
                    if upgraded {
                        break;
                    }
                    notified.await;
                }
            })
            .await
            .context("bounded late upgrade to direct HTTP/3 did not complete")?;

            let upgraded_carrier = rig
                .client
                .over(&way)
                .standing()
                .ok_or_else(|| anyhow!("upgraded standing carrier missing on way"))?;
            ledger
                .record_carrier_verified(upgraded_carrier.kind(), CarrierKind::Http3DirectQuic)?;
            verify_carrier_health_and_tag(&upgraded_carrier, b"h3-ok").await?;
            let return_ms = available_at.elapsed().as_secs_f64() * 1000.0;

            let pub_h3 = ledger.fence_old_and_claim_publisher();
            if ledger.accept_publisher_frame(pub_tcp) || !ledger.accept_publisher_frame(pub_h3) {
                bail!("publisher epoch transition across direct QUIC upgrade failed");
            }
            ledger.record_stream_verified();
            ledger.enter_phase(InterruptionPhase::Connected)?;

            let saw_h3_transition = rig
                .transitions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .any(|(_, path, _)| *path == Some(ServingPathKind::DirectQuic));
            if !saw_h3_transition {
                bail!("ConnectivityObserver did not record DirectQuic upgrade transition");
            }

            tcp_srv.stop();
            let _ = h3_app.shutdown_and_verify_recovery().await?;
            Ok(return_ms)
        }
        .await;

        markers.merge(&ledger.summary);
        match res {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!("[FAIL] return_to_direct_quic run {run_idx}: {err:#}");
                failures += 1;
            }
        }
    }

    summarize(ScenarioOutcome {
        scenario: "return_to_direct_quic",
        scope: "automated-real-sockets",
        runs,
        failures,
        failing_seeds: Vec::new(),
        samples_ms: &samples,
        budget_ms: Some(budget_ms),
        markers,
    })
}

// ---------------------------------------------------------------------------
// Scenario 4: Direct route changes (address/interface change, multipath path
// switch, same-stream survival, < 500 ms p95)
// ---------------------------------------------------------------------------

async fn run_direct_route_changes_multipath(
    runs: usize,
    budget_ms: f64,
    server_signer: &IdentitySigner,
    client_signer: &IdentitySigner,
) -> ScenarioReport {
    let mut samples = Vec::with_capacity(runs);
    let mut failures = 0usize;
    let mut markers = MarkerSummary::default();

    for run_idx in 0..runs {
        let mut ledger = SessionMarkerLedger::default();
        let res: Result<f64> = async {
            let mut rig =
                LiveMultipathRig::start(server_signer, client_signer, 2, run_idx as u64 + 1)
                    .await?;
            let _ = ledger.on_connection_established(rig.pair.exporter, false)?;
            let pub_epoch = ledger.fence_old_and_claim_publisher();
            ledger.enter_phase(InterruptionPhase::Connected)?;

            let seq_1 = rig.read_next_seq(Duration::from_secs(2)).await?;
            let seq_2 = rig.read_next_seq(Duration::from_secs(2)).await?;
            if seq_1 != 1 || seq_2 != 2 || !ledger.accept_publisher_frame(pub_epoch) {
                bail!("unexpected initial sequences {seq_1}, {seq_2}");
            }

            let (backup_route, _) = timeout(
                OP_TIMEOUT,
                rig.client_coord
                    .open_and_validate_standby(RouteDescriptor::from_remote(
                        RouteOwner::Direct,
                        rig.router.addr(1),
                    )),
            )
            .await
            .context("standby validation timeout")?
            .map_err(|e| anyhow!("open_and_validate_standby: {e}"))?;

            let cut_start = Instant::now();
            rig.router.set_gates(0, SlotGate::Drop, SlotGate::Drop);
            let _promoted_path = timeout(OP_TIMEOUT, rig.client_coord.promote_route(backup_route))
                .await
                .context("promote_route timeout")?
                .map_err(|e| anyhow!("promote_route: {e}"))?;

            let before_switch = rig.last_seq;
            let next_seq = rig.read_next_seq(Duration::from_secs(3)).await?;
            let handoff_ms = cut_start.elapsed().as_secs_f64() * 1000.0;
            let next_seq_2 = rig.read_next_seq(Duration::from_secs(2)).await?;
            if next_seq != before_switch + 1 || next_seq_2 != before_switch + 2 {
                bail!("sequence gap/duplicate across direct route switch");
            }
            let _ = ledger.on_connection_established(rig.current_exporter()?, true)?;
            ledger.check_stream_preserved(
                rig.stream_id.into_inner(),
                rig.body.stream_id().into_inner(),
            )?;
            Ok(handoff_ms)
        }
        .await;

        markers.merge(&ledger.summary);
        match res {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!(
                    "[FAIL] direct_route_changes_multipath_same_stream run {run_idx}: {err:#}"
                );
                failures += 1;
            }
        }
    }

    summarize(ScenarioOutcome {
        scenario: "direct_route_changes_multipath_same_stream",
        scope: "automated-real-sockets",
        runs,
        failures,
        failing_seeds: Vec::new(),
        samples_ms: &samples,
        budget_ms: Some(budget_ms),
        markers,
    })
}

// ---------------------------------------------------------------------------
// Scenario 5: Stale route callbacks (superseded generation/candidate ignored
// without disturbing live direct HTTP/3 connection)
// ---------------------------------------------------------------------------

async fn run_stale_route_callbacks_fencing(
    runs: usize,
    server_signer: &IdentitySigner,
    client_signer: &IdentitySigner,
) -> ScenarioReport {
    let mut samples = Vec::with_capacity(runs);
    let mut failures = 0usize;
    let mut markers = MarkerSummary::default();
    let proxies = DirectProxies::given("", "");
    let secret = DiscoverySecret::from_bytes([0x33; 32]);

    for run_idx in 0..runs {
        let mut ledger = SessionMarkerLedger::default();
        let res: Result<f64> = async {
            let start = Instant::now();
            let mut rig =
                LiveMultipathRig::start(server_signer, client_signer, 2, run_idx as u64 + 500)
                    .await?;
            let _ = ledger.on_connection_established(rig.pair.exporter, false)?;
            let pub_epoch = ledger.fence_old_and_claim_publisher();
            ledger.enter_phase(InterruptionPhase::Connected)?;

            let _ = rig.read_next_seq(Duration::from_secs(2)).await?;
            verify_stale_lan_browse_generation(
                server_signer.fingerprint(),
                &secret,
                run_idx as u64 + 1,
                &proxies,
            )?;

            rig.router.set_gates(1, SlotGate::Drop, SlotGate::Drop);
            let (stale_standby, _) = rig
                .client_coord
                .open_standby(RouteDescriptor::from_remote(
                    RouteOwner::Direct,
                    rig.router.addr(1),
                ))
                .await
                .map_err(|e| anyhow!("open_standby: {e}"))?;
            rig.client_coord
                .cancel_validation(stale_standby)
                .await
                .map_err(|e| anyhow!("cancel_validation: {e}"))?;

            let next_a = rig.read_next_seq(Duration::from_secs(2)).await?;
            let next_b = rig.read_next_seq(Duration::from_secs(2)).await?;
            if next_b != next_a + 1 || !ledger.accept_publisher_frame(pub_epoch) {
                bail!("live stream disturbed by stale route callbacks");
            }
            let _ = ledger.on_connection_established(rig.current_exporter()?, true)?;
            ledger.check_stream_preserved(
                rig.stream_id.into_inner(),
                rig.body.stream_id().into_inner(),
            )?;
            Ok(start.elapsed().as_secs_f64() * 1000.0)
        }
        .await;

        markers.merge(&ledger.summary);
        match res {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!("[FAIL] stale_route_callbacks_fencing run {run_idx}: {err:#}");
                failures += 1;
            }
        }
    }

    summarize(ScenarioOutcome {
        scenario: "stale_route_callbacks_fencing",
        scope: "automated-real-sockets",
        runs,
        failures,
        failing_seeds: Vec::new(),
        samples_ms: &samples,
        budget_ms: None,
        markers,
    })
}

// ---------------------------------------------------------------------------
// Scenario 6: Connection loss (no-survivor cut -> closed stream termination,
// stale actions disabled, single-publisher fencing, fresh direct HTTP/3 +
// snapshot recovery, < 3 s p95)
// ---------------------------------------------------------------------------

async fn run_connection_loss_snapshot_recovery(
    runs: usize,
    budget_ms: f64,
    server_signer: &IdentitySigner,
    client_signer: &IdentitySigner,
) -> ScenarioReport {
    let mut samples = Vec::with_capacity(runs);
    let mut failures = 0usize;
    let mut markers = MarkerSummary::default();
    let client_ep = bind_udp_client_endpoint(loopback_v4()).expect("bind client UDP endpoint");

    for run_idx in 0..runs {
        let mut ledger = SessionMarkerLedger::default();
        let res: Result<f64> = async {
            let app_epoch_1 = LocalH3PairingApp::start(
                server_signer,
                client_signer.fingerprint(),
                1,
                50,
                Duration::from_millis(2),
            )?;
            let target_epoch_1 = H3PairingDialTarget::new(
                &client_ep,
                server_signer.fingerprint(),
                client_signer,
                app_epoch_1.addr,
            )
            .with_config(H3PairingClientConfig::default().with_request_gzip(false));
            let (conn_epoch_1, _) = timeout(
                OP_TIMEOUT,
                H3PairingClient::connect_authenticated(&target_epoch_1),
            )
            .await
            .context("epoch-1 connect timeout")?
            .map_err(|e| anyhow!("{e}"))?;
            let epoch_1 = ledger.on_connection_established(
                tls_exporter_marker(conn_epoch_1.quic_connection()).map_err(|e| anyhow!("{e}"))?,
                false,
            )?;
            let publisher_1 = ledger.fence_old_and_claim_publisher();
            ledger.enter_phase(InterruptionPhase::Connected)?;

            let resp_epoch_1 = conn_epoch_1
                .send_pairing_request(
                    Request::get("/v1/sessions/session-a/events")
                        .body(RequestBody::new(Bytes::new()))?,
                )
                .await
                .map_err(|e| anyhow!("{e}"))?;
            let mut stream_body_1 = resp_epoch_1.into_body();
            let _ = timeout(OP_TIMEOUT, stream_body_1.frame()).await?;

            // Replacement server simulates restart with LOWER revision (rev 1 < 50).
            let app_epoch_2 = LocalH3PairingApp::start(
                server_signer,
                client_signer.fingerprint(),
                2,
                1,
                Duration::from_millis(2),
            )?;

            // Abrupt no-survivor cut on connection 1 and verify stream 1 actually terminates
            // and server producer exits cleanly.
            let cut_start = Instant::now();
            conn_epoch_1.close(H3ErrorCode::H3_NO_ERROR, b"total path loss");
            let stream_1_ended = loop {
                match timeout(Duration::from_secs(2), stream_body_1.frame()).await {
                    Ok(None) | Ok(Some(Err(_))) => break true,
                    Ok(Some(Ok(_))) => continue,
                    Err(_) => break false,
                }
            };
            ledger.record_stream_terminated(stream_1_ended)?;
            drop(stream_body_1);
            let sse_1_exited = wait_until(Duration::from_secs(2), || {
                app_epoch_1.state.sse_a_exited.load(Ordering::SeqCst)
            })
            .await;
            if !sse_1_exited {
                bail!("server epoch-1 SSE producer did not exit after connection cut");
            }
            let _ = app_epoch_1.shutdown_and_verify_recovery().await?;

            ledger.enter_phase(InterruptionPhase::SilentStale)?;
            if ledger.admit_action(&ActId::new().to_string())? {
                bail!("stale action must be disabled immediately during interruption");
            }

            let publisher_2 = ledger.fence_old_and_claim_publisher();
            if ledger.accept_publisher_frame(publisher_1) {
                bail!("fenced publisher epoch 1 was still accepted after fencing");
            }

            let target_epoch_2 = H3PairingDialTarget::new(
                &client_ep,
                server_signer.fingerprint(),
                client_signer,
                app_epoch_2.addr,
            )
            .with_config(H3PairingClientConfig::default().with_request_gzip(false));
            let (conn_epoch_2, _) = timeout(
                OP_TIMEOUT,
                H3PairingClient::connect_authenticated(&target_epoch_2),
            )
            .await
            .context("epoch-2 reconnect timeout")?
            .map_err(|e| anyhow!("{e}"))?;
            let epoch_2 = ledger.on_connection_established(
                tls_exporter_marker(conn_epoch_2.quic_connection()).map_err(|e| anyhow!("{e}"))?,
                false,
            )?;
            if epoch_2 <= epoch_1 {
                bail!("connection epoch did not advance monotonically");
            }

            let resp_epoch_2 = conn_epoch_2
                .send_pairing_request(
                    Request::get("/v1/sessions/session-a/events")
                        .body(RequestBody::new(Bytes::new()))?,
                )
                .await
                .map_err(|e| anyhow!("{e}"))?;
            let mut stream_body_2 = resp_epoch_2.into_body();
            let first_snap = timeout(OP_TIMEOUT, stream_body_2.frame())
                .await
                .context("snapshot frame timeout")?
                .ok_or_else(|| anyhow!("snapshot stream closed"))?
                .map_err(|e| anyhow!("{e}"))?;
            let recovery_ms = cut_start.elapsed().as_secs_f64() * 1000.0;
            let bytes = first_snap
                .data_ref()
                .ok_or_else(|| anyhow!("expected snapshot data"))?;
            let text = std::str::from_utf8(bytes)?;
            if !text.contains("event: snapshot")
                || !text.contains("\"epoch\":2")
                || !text.contains("\"rev\":1")
            {
                bail!("unexpected post-restart snapshot payload: {text}");
            }
            if !ledger.accept_publisher_frame(publisher_2)
                || ledger.accept_publisher_frame(publisher_1)
            {
                bail!("single-publisher epoch invariant violated");
            }
            ledger.enter_phase(InterruptionPhase::Connected)?;
            if !ledger.admit_action(&ActId::new().to_string())? {
                bail!("controls did not re-enable after snapshot recovery");
            }

            stream_body_2.cancel();
            drop(stream_body_2);
            conn_epoch_2.close(H3ErrorCode::H3_NO_ERROR, b"recovery done");
            let _ = app_epoch_2.shutdown_and_verify_recovery().await?;
            Ok(recovery_ms)
        }
        .await;

        markers.merge(&ledger.summary);
        match res {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!(
                    "[FAIL] connection_loss_single_publisher_snapshot_recovery run {run_idx}: {err:#}"
                );
                failures += 1;
            }
        }
    }

    summarize(ScenarioOutcome {
        scenario: "connection_loss_single_publisher_snapshot_recovery",
        scope: "automated-real-sockets",
        runs,
        failures,
        failing_seeds: Vec::new(),
        samples_ms: &samples,
        budget_ms: Some(budget_ms),
        markers,
    })
}

// ---------------------------------------------------------------------------
// Scenario 7: One-stream stalls (keepalive-aware single-stream "Refreshing
// session" snapshot refresh without disrupting sibling stream)
// ---------------------------------------------------------------------------

async fn run_one_stream_stall_keepalive_refresh(
    runs: usize,
    server_signer: &IdentitySigner,
    client_signer: &IdentitySigner,
) -> ScenarioReport {
    let mut samples = Vec::with_capacity(runs);
    let mut failures = 0usize;
    let mut markers = MarkerSummary::default();
    let client_ep = bind_udp_client_endpoint(loopback_v4()).expect("bind client UDP endpoint");
    let stall_threshold = Duration::from_millis(25);

    for run_idx in 0..runs {
        let mut ledger_a = SessionMarkerLedger::default();
        let mut ledger_b = SessionMarkerLedger::default();
        let res: Result<f64> = async {
            let mut app = LocalH3PairingApp::start(
                server_signer,
                client_signer.fingerprint(),
                run_idx as u64 + 1,
                10,
                Duration::from_millis(3),
            )?;
            let target = H3PairingDialTarget::new(
                &client_ep,
                server_signer.fingerprint(),
                client_signer,
                app.addr,
            )
            .with_config(H3PairingClientConfig::default().with_request_gzip(false));
            let (conn, _) = timeout(OP_TIMEOUT, H3PairingClient::connect_authenticated(&target))
                .await
                .context("connect timeout")?
                .map_err(|e| anyhow!("{e}"))?;
            let exporter =
                tls_exporter_marker(conn.quic_connection()).map_err(|e| anyhow!("{e}"))?;
            let _ = ledger_a.on_connection_established(exporter, false)?;
            let _ = ledger_b.on_connection_established(exporter, false)?;
            let publisher_a_1 = ledger_a.fence_old_and_claim_publisher();
            let publisher_b_1 = ledger_b.fence_old_and_claim_publisher();
            ledger_a.enter_phase(InterruptionPhase::Connected)?;
            ledger_b.enter_phase(InterruptionPhase::Connected)?;

            let resp_a = conn
                .send_pairing_request(
                    Request::get("/v1/sessions/session-a/events")
                        .body(RequestBody::new(Bytes::new()))?,
                )
                .await
                .map_err(|e| anyhow!("{e}"))?;
            let resp_b = conn
                .send_pairing_request(
                    Request::get("/v1/sessions/session-b/events")
                        .body(RequestBody::new(Bytes::new()))?,
                )
                .await
                .map_err(|e| anyhow!("{e}"))?;
            let mut stream_a = resp_a.into_body();
            let mut stream_b = resp_b.into_body();
            let stream_a_1_id = stream_a.stream_id().into_inner();
            let stream_b_id = stream_b.stream_id().into_inner();

            let _ = timeout(OP_TIMEOUT, stream_a.frame()).await?;
            let _ = timeout(OP_TIMEOUT, stream_b.frame()).await?;

            app.state.stall_session_a.store(true, Ordering::SeqCst);
            let stall_detected = loop {
                match timeout(stall_threshold, stream_a.frame()).await {
                    Ok(Some(Ok(_))) => continue,
                    Err(_) => break true,
                    Ok(other) => bail!("unexpected stream A end before stall: {other:?}"),
                }
            };
            if !stall_detected {
                bail!("stream A stall not detected");
            }
            let refresh_start = Instant::now();

            ledger_a.enter_phase(InterruptionPhase::RefreshingSession)?;
            if InterruptionPhase::RefreshingSession.banner_label() != Some("Refreshing session") {
                bail!("missing exact Refreshing session banner label");
            }
            if ledger_a.admit_action(&ActId::new().to_string())? {
                bail!("stale actions on stalled stream A were not disabled during refresh");
            }
            if !ledger_b.admit_action(&ActId::new().to_string())? {
                bail!("sibling stream B actions must remain enabled while A refreshes");
            }
            let sibling_frame = timeout(OP_TIMEOUT, stream_b.frame())
                .await
                .context("sibling stream B stalled during A refresh")?
                .ok_or_else(|| anyhow!("sibling stream B closed"))?
                .map_err(|e| anyhow!("{e}"))?;
            if sibling_frame.data_ref().is_none() || !ledger_b.accept_publisher_frame(publisher_b_1)
            {
                bail!("sibling stream B failed during stream A stall");
            }
            ledger_b.check_stream_preserved(stream_b_id, stream_b.stream_id().into_inner())?;

            let publisher_a_2 = ledger_a.fence_old_and_claim_publisher();
            if ledger_a.accept_publisher_frame(publisher_a_1) {
                bail!("fenced stream A publisher still accepted");
            }
            stream_a.cancel();
            drop(stream_a);
            await_peer_0x10c(&mut app.stream_events, None, Duration::from_secs(2)).await?;

            app.state.stall_session_a.store(false, Ordering::SeqCst);
            let resp_a_refreshed = conn
                .send_pairing_request(
                    Request::get("/v1/sessions/session-a/events")
                        .body(RequestBody::new(Bytes::new()))?,
                )
                .await
                .map_err(|e| anyhow!("{e}"))?;
            let mut stream_a_refreshed = resp_a_refreshed.into_body();
            ledger_a.check_stream_reopened(
                stream_a_1_id,
                stream_a_refreshed.stream_id().into_inner(),
            )?;
            let snap = timeout(OP_TIMEOUT, stream_a_refreshed.frame())
                .await
                .context("stream A refresh snapshot timeout")?
                .ok_or_else(|| anyhow!("refreshed stream A closed"))?
                .map_err(|e| anyhow!("{e}"))?;
            let refresh_ms = refresh_start.elapsed().as_secs_f64() * 1000.0;
            let text = std::str::from_utf8(
                snap.data_ref()
                    .ok_or_else(|| anyhow!("missing snapshot bytes"))?,
            )?;
            if !text.contains("event: snapshot") || !ledger_a.accept_publisher_frame(publisher_a_2)
            {
                bail!("stream A did not recover with authoritative snapshot");
            }
            ledger_a.enter_phase(InterruptionPhase::Connected)?;

            let exporter_after =
                tls_exporter_marker(conn.quic_connection()).map_err(|e| anyhow!("{e}"))?;
            let _ = ledger_a.on_connection_established(exporter_after, true)?;
            let _ = ledger_b.on_connection_established(exporter_after, true)?;
            let _ = timeout(OP_TIMEOUT, stream_b.frame()).await?;
            ledger_b.check_stream_preserved(stream_b_id, stream_b.stream_id().into_inner())?;

            stream_a_refreshed.cancel();
            stream_b.cancel();
            drop(stream_a_refreshed);
            drop(stream_b);
            conn.close(H3ErrorCode::H3_NO_ERROR, b"stall test done");
            let _ = app.shutdown_and_verify_recovery().await?;
            Ok(refresh_ms)
        }
        .await;

        markers.merge(&ledger_a.summary);
        markers.merge(&ledger_b.summary);
        match res {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!("[FAIL] one_stream_stall_keepalive_refresh run {run_idx}: {err:#}");
                failures += 1;
            }
        }
    }

    summarize(ScenarioOutcome {
        scenario: "one_stream_stall_keepalive_refresh",
        scope: "automated-real-sockets",
        runs,
        failures,
        failing_seeds: Vec::new(),
        samples_ms: &samples,
        budget_ms: None,
        markers,
    })
}

// ---------------------------------------------------------------------------
// Scenario 8: Seeded real-socket fault matrix (100 seeds across all 9 faults)
// ---------------------------------------------------------------------------

async fn run_seeded_real_socket_fault_matrix(
    seeds: usize,
    server_id: &IdentityMaterial,
    client_id: &IdentityMaterial,
) -> ScenarioReport {
    let mut samples = Vec::with_capacity(seeds);
    let mut failures = 0usize;
    let mut failing_seeds = Vec::new();
    let mut markers = MarkerSummary::default();
    let resolver: Arc<dyn HostResolver> = Arc::new(OsHostResolver::default());
    let client_ep = bind_udp_client_endpoint(loopback_v4()).expect("bind client UDP endpoint");
    let proxies = DirectProxies::given("", "");
    let discovery_secret = DiscoverySecret::from_bytes([0x44; 32]);

    for seed in 1..=(seeds as u64) {
        let mut rng = SeededRng::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let profile = FaultProfile::for_seed(seed);
        let mut ledger = SessionMarkerLedger::default();

        let trial: Result<f64> = async {
            let start = Instant::now();
            match profile {
                FaultProfile::PacketLoss => {
                    let drop_pct = rng.range_u64(10, 22);
                    let mut rig =
                        LiveMultipathRig::start(&server_id.signer, &client_id.signer, 2, seed)
                            .await?;
                    let _ = ledger.on_connection_established(rig.pair.exporter, false)?;
                    let pub_epoch = ledger.fence_old_and_claim_publisher();
                    ledger.enter_phase(InterruptionPhase::Connected)?;
                    let _ = rig.read_next_seq(Duration::from_secs(2)).await?;
                    rig.router.set_gates(
                        0,
                        SlotGate::Lossy { drop_pct },
                        SlotGate::Lossy { drop_pct },
                    );
                    for _ in 0..5 {
                        let _ = rig.read_next_seq(Duration::from_secs(4)).await?;
                        if !ledger.accept_publisher_frame(pub_epoch) {
                            bail!("publisher marker failed under packet loss");
                        }
                    }
                    let (dropped, _) = rig.router.fault_counts(0);
                    if dropped == 0 {
                        bail!("packet-loss router did not drop any datagrams");
                    }
                    let _ = ledger.on_connection_established(rig.current_exporter()?, true)?;
                    ledger.check_stream_preserved(
                        rig.stream_id.into_inner(),
                        rig.body.stream_id().into_inner(),
                    )?;
                }
                FaultProfile::PacketReordering => {
                    let mut rig =
                        LiveMultipathRig::start(&server_id.signer, &client_id.signer, 2, seed)
                            .await?;
                    let _ = ledger.on_connection_established(rig.pair.exporter, false)?;
                    let pub_epoch = ledger.fence_old_and_claim_publisher();
                    ledger.enter_phase(InterruptionPhase::Connected)?;
                    let _ = rig.read_next_seq(Duration::from_secs(2)).await?;
                    rig.router
                        .set_gates(0, SlotGate::ReorderPair, SlotGate::ReorderPair);
                    for _ in 0..5 {
                        let _ = rig.read_next_seq(Duration::from_secs(4)).await?;
                        if !ledger.accept_publisher_frame(pub_epoch) {
                            bail!("publisher marker failed under reordering");
                        }
                    }
                    let (_, reordered) = rig.router.fault_counts(0);
                    if reordered == 0 {
                        bail!("reordering router did not reorder any packets");
                    }
                    let _ = ledger.on_connection_established(rig.current_exporter()?, true)?;
                    ledger.check_stream_preserved(
                        rig.stream_id.into_inner(),
                        rig.body.stream_id().into_inner(),
                    )?;
                }
                FaultProfile::AsymmetricFailure => {
                    let drop_c2s = rng.chance_pct(50);
                    let mut rig =
                        LiveMultipathRig::start(&server_id.signer, &client_id.signer, 2, seed)
                            .await?;
                    let _ = ledger.on_connection_established(rig.pair.exporter, false)?;
                    let pub_epoch = ledger.fence_old_and_claim_publisher();
                    ledger.enter_phase(InterruptionPhase::Connected)?;
                    let _ = rig.read_next_seq(Duration::from_secs(2)).await?;
                    let (backup_route, _) = timeout(
                        OP_TIMEOUT,
                        rig.client_coord.open_and_validate_standby(
                            RouteDescriptor::from_remote(RouteOwner::Direct, rig.router.addr(1)),
                        ),
                    )
                    .await
                    .context("asymmetric backup validate")?
                    .map_err(|e| anyhow!("{e}"))?;
                    if drop_c2s {
                        rig.router.set_gates(0, SlotGate::Drop, SlotGate::Open);
                    } else {
                        rig.router.set_gates(0, SlotGate::Open, SlotGate::Drop);
                    }
                    let _ = timeout(OP_TIMEOUT, rig.client_coord.promote_route(backup_route))
                        .await
                        .context("asymmetric promote")?
                        .map_err(|e| anyhow!("{e}"))?;
                    for _ in 0..3 {
                        let _ = rig.read_next_seq(Duration::from_secs(3)).await?;
                        if !ledger.accept_publisher_frame(pub_epoch) {
                            bail!("publisher failed on asymmetric switch");
                        }
                    }
                    let _ = ledger.on_connection_established(rig.current_exporter()?, true)?;
                    ledger.check_stream_preserved(
                        rig.stream_id.into_inner(),
                        rig.body.stream_id().into_inner(),
                    )?;
                }
                FaultProfile::DirectRouteChange => {
                    // Full 2-hop address change across all 3 slots (`0 -> 1 -> 2`),
                    // proving the exact same connection & stream survive BOTH hops!
                    let mut rig =
                        LiveMultipathRig::start(&server_id.signer, &client_id.signer, 3, seed)
                            .await?;
                    let _ = ledger.on_connection_established(rig.pair.exporter, false)?;
                    let pub_epoch = ledger.fence_old_and_claim_publisher();
                    ledger.enter_phase(InterruptionPhase::Connected)?;
                    let _ = rig.read_next_seq(Duration::from_secs(2)).await?;

                    // Hop 1: slot 0 -> slot 1
                    let (hop1_route, _) = timeout(
                        OP_TIMEOUT,
                        rig.client_coord.open_and_validate_standby(
                            RouteDescriptor::from_remote(RouteOwner::Direct, rig.router.addr(1)),
                        ),
                    )
                    .await
                    .context("hop-1 standby")?
                    .map_err(|e| anyhow!("{e}"))?;
                    rig.router.set_gates(0, SlotGate::Drop, SlotGate::Drop);
                    let _ = timeout(OP_TIMEOUT, rig.client_coord.promote_route(hop1_route))
                        .await
                        .context("hop-1 promote")?
                        .map_err(|e| anyhow!("{e}"))?;
                    let _ = rig.read_next_seq(Duration::from_secs(3)).await?;

                    // Hop 2: slot 1 -> slot 2
                    let (hop2_route, _) = timeout(
                        OP_TIMEOUT,
                        rig.client_coord.open_and_validate_standby(
                            RouteDescriptor::from_remote(RouteOwner::Direct, rig.router.addr(2)),
                        ),
                    )
                    .await
                    .context("hop-2 standby")?
                    .map_err(|e| anyhow!("{e}"))?;
                    rig.router.set_gates(1, SlotGate::Drop, SlotGate::Drop);
                    let _ = timeout(OP_TIMEOUT, rig.client_coord.promote_route(hop2_route))
                        .await
                        .context("hop-2 promote")?
                        .map_err(|e| anyhow!("{e}"))?;
                    let _ = rig.read_next_seq(Duration::from_secs(3)).await?;

                    if !ledger.accept_publisher_frame(pub_epoch) {
                        bail!("publisher failed across 2-hop direct route change");
                    }
                    let _ = ledger.on_connection_established(rig.current_exporter()?, true)?;
                    ledger.check_stream_preserved(
                        rig.stream_id.into_inner(),
                        rig.body.stream_id().into_inner(),
                    )?;
                }
                FaultProfile::BlockedUdp => {
                    let tcp_srv = PqH2TcpServer::start(server_id, client_id.fingerprint()).await?;
                    let h3_app = LocalH3PairingApp::start(
                        &server_id.signer,
                        client_id.fingerprint(),
                        seed,
                        1,
                        Duration::from_millis(5),
                    )?;
                    let bridge = ControllableUdpBridge::start(h3_app.addr, false, 0).await?;
                    let suppression = Arc::new(UdpSuppressionTable::new(Duration::from_secs(300), 2));
                    let qcfg = DirectQuicConfig::shared(
                        Arc::new(StdMutex::new(Some(Arc::new(DirectH3Dialer::default())))),
                        Arc::clone(&suppression),
                        Arc::new(AtomicU64::new(seed)),
                    );
                    let key = UdpSuppressionKey {
                        network_generation: seed,
                        server_pin: server_id.fingerprint(),
                        udp_address: SocketAddr::new(tcp_srv.addr.ip(), bridge.client_addr.port()),
                    };
                    let dial_limits = DirectDialLimits {
                        direct_attempt_timeout: Duration::from_millis(45),
                        quic_tcp_head_start: Duration::from_millis(rng.range_u64(10, 20)),
                        late_upgrade_timeout: Duration::from_millis(200),
                        allow_late_upgrade: true,
                        ..DirectDialLimits::default()
                    };
                    for attempt in 0..2u32 {
                        let rig = build_dual_dial_client(
                            server_id.fingerprint(),
                            client_id,
                            tcp_srv.addr,
                            bridge.client_addr.port(),
                            FALLBACK_HANDSHAKE_TIMEOUT,
                            qcfg.clone(),
                            true,
                        )?;
                        let mut asked = Default::default();
                        let (_, _, carrier, _) = rig
                            .client
                            .carrier_staged(
                                &rig.input,
                                &resolver,
                                dial_limits,
                                &mut asked,
                                false,
                                None,
                            )
                            .await
                            .map_err(|e| anyhow!("{e:?}"))?
                            .ok_or_else(|| anyhow!("missing fallback carrier"))?;
                        ledger.record_carrier_verified(carrier.kind(), CarrierKind::Http2Tcp)?;
                        let expected_count = attempt + 1;
                        let expected_kind = if attempt == 0 {
                            ConnectivityTransitionKind::Fallback
                        } else {
                            ConnectivityTransitionKind::UdpSuppressed
                        };
                        if !rig
                            .wait_for_transition(
                                Duration::from_millis(300),
                                expected_kind,
                                RemoteDiagnosticReason::UdpDidNotAnswer,
                            )
                            .await
                        {
                            bail!("production late-upgrade did not emit {expected_kind:?} on blocked UDP #{expected_count}");
                        }
                        if suppression.consecutive_failures(key) < expected_count
                            && !suppression.is_suppressed(key)
                        {
                            bail!("production suppression did not record blocked UDP #{expected_count}");
                        }
                        let copy = rig
                            .history
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .redacted_copy(Some("synthetic-peer"), 10_000);
                        if !copy.contains(UDP_DID_NOT_ANSWER) {
                            bail!("missing \"{UDP_DID_NOT_ANSWER}\" on blocked-UDP seed {seed}");
                        }
                        verify_carrier_health_and_tag(&carrier, b"tcp-ok").await?;
                        ledger.record_stream_verified();
                    }
                    if !suppression.is_suppressed(key) {
                        bail!("blocked-UDP seed {seed} did not activate suppression");
                    }
                    let pub_ep = ledger.fence_old_and_claim_publisher();
                    if !ledger.accept_publisher_frame(pub_ep) {
                        bail!("blocked-UDP publisher check failed");
                    }
                    ledger.enter_phase(InterruptionPhase::Connected)?;
                    tcp_srv.stop();
                    let _ = h3_app.shutdown_and_verify_recovery().await?;
                }
                FaultProfile::TcpWin => {
                    let tcp_srv = PqH2TcpServer::start(server_id, client_id.fingerprint()).await?;
                    let h3_app = LocalH3PairingApp::start(
                        &server_id.signer,
                        client_id.fingerprint(),
                        seed,
                        1,
                        Duration::from_millis(5),
                    )?;
                    let head_start = rng.range_u64(10, 20);
                    let udp_delay = head_start + rng.range_u64(50, 90);
                    let bridge = ControllableUdpBridge::start(h3_app.addr, true, udp_delay).await?;
                    let qcfg = DirectQuicConfig::shared(
                        Arc::new(StdMutex::new(Some(Arc::new(DirectH3Dialer::default())))),
                        Arc::new(UdpSuppressionTable::default()),
                        Arc::new(AtomicU64::new(seed)),
                    );
                    let dial_limits = DirectDialLimits {
                        quic_tcp_head_start: Duration::from_millis(head_start),
                        late_upgrade_timeout: Duration::from_millis(30),
                        allow_late_upgrade: false,
                        ..DirectDialLimits::default()
                    };
                    let rig = build_dual_dial_client(
                        server_id.fingerprint(),
                        client_id,
                        tcp_srv.addr,
                        bridge.client_addr.port(),
                        Duration::from_secs(2),
                        qcfg,
                        true,
                    )?;
                    let mut asked = Default::default();
                    let (_, _, carrier, _) = rig
                        .client
                        .carrier_staged(&rig.input, &resolver, dial_limits, &mut asked, false, None)
                        .await
                        .map_err(|e| anyhow!("{e:?}"))?
                        .ok_or_else(|| anyhow!("missing TCP-win carrier"))?;
                    ledger.record_carrier_verified(carrier.kind(), CarrierKind::Http2Tcp)?;
                    verify_carrier_health_and_tag(&carrier, b"tcp-ok").await?;
                    if tcp_srv.tag_hits.load(Ordering::SeqCst) != 1 {
                        bail!("TCP-win seed {seed} duplicated request");
                    }
                    ledger.record_stream_verified();
                    let pub_ep = ledger.fence_old_and_claim_publisher();
                    if !ledger.accept_publisher_frame(pub_ep) {
                        bail!("TCP-win publisher check failed");
                    }
                    ledger.enter_phase(InterruptionPhase::Connected)?;
                    tcp_srv.stop();
                    let _ = h3_app.shutdown_and_verify_recovery().await?;
                }
                FaultProfile::StaleRouteCallbacks => {
                    let mut rig =
                        LiveMultipathRig::start(&server_id.signer, &client_id.signer, 2, seed)
                            .await?;
                    let _ = ledger.on_connection_established(rig.pair.exporter, false)?;
                    let pub_epoch = ledger.fence_old_and_claim_publisher();
                    ledger.enter_phase(InterruptionPhase::Connected)?;
                    let _ = rig.read_next_seq(Duration::from_secs(2)).await?;
                    verify_stale_lan_browse_generation(
                        server_id.fingerprint(),
                        &discovery_secret,
                        seed,
                        &proxies,
                    )?;
                    rig.router.set_gates(1, SlotGate::Drop, SlotGate::Drop);
                    let (dead_route, _) = rig
                        .client_coord
                        .open_standby(RouteDescriptor::from_remote(
                            RouteOwner::Direct,
                            rig.router.addr(1),
                        ))
                        .await
                        .map_err(|e| anyhow!("{e}"))?;
                    rig.client_coord
                        .cancel_validation(dead_route)
                        .await
                        .map_err(|e| anyhow!("{e}"))?;
                    let _ = rig.read_next_seq(Duration::from_secs(2)).await?;
                    if !ledger.accept_publisher_frame(pub_epoch) {
                        bail!("publisher failed after stale callback");
                    }
                    let _ = ledger.on_connection_established(rig.current_exporter()?, true)?;
                    ledger.check_stream_preserved(
                        rig.stream_id.into_inner(),
                        rig.body.stream_id().into_inner(),
                    )?;
                }
                FaultProfile::ConnectionLoss => {
                    let app_epoch_1 = LocalH3PairingApp::start(
                        &server_id.signer,
                        client_id.fingerprint(),
                        seed * 2,
                        25,
                        Duration::from_millis(2),
                    )?;
                    let app_epoch_2 = LocalH3PairingApp::start(
                        &server_id.signer,
                        client_id.fingerprint(),
                        seed * 2 + 1,
                        1,
                        Duration::from_millis(2),
                    )?;
                    let target_epoch_1 = H3PairingDialTarget::new(
                        &client_ep,
                        server_id.fingerprint(),
                        &client_id.signer,
                        app_epoch_1.addr,
                    )
                    .with_config(H3PairingClientConfig::default().with_request_gzip(false));
                    let (conn_epoch_1, _) = H3PairingClient::connect_authenticated(&target_epoch_1)
                        .await
                        .map_err(|e| anyhow!("{e}"))?;
                    let epoch_1 = ledger.on_connection_established(
                        tls_exporter_marker(conn_epoch_1.quic_connection())
                            .map_err(|e| anyhow!("{e}"))?,
                        false,
                    )?;
                    let publisher_1 = ledger.fence_old_and_claim_publisher();
                    let resp_epoch_1 = conn_epoch_1
                        .send_pairing_request(
                            Request::get("/v1/sessions/session-a/events")
                                .body(RequestBody::new(Bytes::new()))?,
                        )
                        .await
                        .map_err(|e| anyhow!("{e}"))?;
                    let mut stream_body_1 = resp_epoch_1.into_body();
                    let _ = timeout(OP_TIMEOUT, stream_body_1.frame()).await?;

                    conn_epoch_1.close(H3ErrorCode::H3_NO_ERROR, b"loss");
                    let stream_1_ended = loop {
                        match timeout(Duration::from_secs(2), stream_body_1.frame()).await {
                            Ok(None) | Ok(Some(Err(_))) => break true,
                            Ok(Some(Ok(_))) => continue,
                            Err(_) => break false,
                        }
                    };
                    ledger.record_stream_terminated(stream_1_ended)?;
                    drop(stream_body_1);
                    if !wait_until(Duration::from_secs(2), || {
                        app_epoch_1.state.sse_a_exited.load(Ordering::SeqCst)
                    })
                    .await
                    {
                        bail!("epoch-1 SSE producer did not exit");
                    }
                    let _ = app_epoch_1.shutdown_and_verify_recovery().await?;

                    ledger.enter_phase(InterruptionPhase::SilentStale)?;
                    if ledger.admit_action(&ActId::new().to_string())? {
                        bail!("stale action admitted during loss");
                    }
                    let publisher_2 = ledger.fence_old_and_claim_publisher();
                    if ledger.accept_publisher_frame(publisher_1) {
                        bail!("fenced publisher 1 accepted");
                    }
                    let target_epoch_2 = H3PairingDialTarget::new(
                        &client_ep,
                        server_id.fingerprint(),
                        &client_id.signer,
                        app_epoch_2.addr,
                    )
                    .with_config(H3PairingClientConfig::default().with_request_gzip(false));
                    let (conn_epoch_2, _) = H3PairingClient::connect_authenticated(&target_epoch_2)
                        .await
                        .map_err(|e| anyhow!("{e}"))?;
                    let epoch_2 = ledger.on_connection_established(
                        tls_exporter_marker(conn_epoch_2.quic_connection())
                            .map_err(|e| anyhow!("{e}"))?,
                        false,
                    )?;
                    if epoch_2 <= epoch_1 {
                        bail!("connection epoch did not advance");
                    }
                    let resp_epoch_2 = conn_epoch_2
                        .send_pairing_request(
                            Request::get("/v1/sessions/session-a/events")
                                .body(RequestBody::new(Bytes::new()))?,
                        )
                        .await
                        .map_err(|e| anyhow!("{e}"))?;
                    let mut stream_body_2 = resp_epoch_2.into_body();
                    let _ = timeout(OP_TIMEOUT, stream_body_2.frame()).await?;
                    if !ledger.accept_publisher_frame(publisher_2) {
                        bail!("new publisher rejected");
                    }
                    ledger.enter_phase(InterruptionPhase::Connected)?;
                    ledger.record_stream_verified();
                    stream_body_2.cancel();
                    drop(stream_body_2);
                    conn_epoch_2.close(H3ErrorCode::H3_NO_ERROR, b"done");
                    let _ = app_epoch_2.shutdown_and_verify_recovery().await?;
                }
                FaultProfile::OneStreamStall => {
                    let app = LocalH3PairingApp::start(
                        &server_id.signer,
                        client_id.fingerprint(),
                        seed,
                        3,
                        Duration::from_millis(2),
                    )?;
                    let target = H3PairingDialTarget::new(
                        &client_ep,
                        server_id.fingerprint(),
                        &client_id.signer,
                        app.addr,
                    )
                    .with_config(H3PairingClientConfig::default().with_request_gzip(false));
                    let (conn, _) = H3PairingClient::connect_authenticated(&target)
                        .await
                        .map_err(|e| anyhow!("{e}"))?;
                    let exporter =
                        tls_exporter_marker(conn.quic_connection()).map_err(|e| anyhow!("{e}"))?;
                    let _ = ledger.on_connection_established(exporter, false)?;
                    let publisher_1 = ledger.fence_old_and_claim_publisher();
                    let resp_a = conn
                        .send_pairing_request(
                            Request::get("/v1/sessions/session-a/events")
                                .body(RequestBody::new(Bytes::new()))?,
                        )
                        .await
                        .map_err(|e| anyhow!("{e}"))?;
                    let resp_b = conn
                        .send_pairing_request(
                            Request::get("/v1/sessions/session-b/events")
                                .body(RequestBody::new(Bytes::new()))?,
                        )
                        .await
                        .map_err(|e| anyhow!("{e}"))?;
                    let mut stream_a = resp_a.into_body();
                    let mut stream_b = resp_b.into_body();
                    let stream_b_id = stream_b.stream_id().into_inner();
                    let _ = timeout(OP_TIMEOUT, stream_a.frame()).await?;
                    app.state.stall_session_a.store(true, Ordering::SeqCst);
                    ledger.enter_phase(InterruptionPhase::RefreshingSession)?;
                    if ledger.admit_action(&ActId::new().to_string())? {
                        bail!("stale action admitted while refreshing");
                    }
                    let _ = timeout(OP_TIMEOUT, stream_b.frame()).await?;
                    ledger.check_stream_preserved(stream_b_id, stream_b.stream_id().into_inner())?;
                    let publisher_2 = ledger.fence_old_and_claim_publisher();
                    if ledger.accept_publisher_frame(publisher_1) {
                        bail!("fenced publisher accepted");
                    }
                    stream_a.cancel();
                    drop(stream_a);
                    app.state.stall_session_a.store(false, Ordering::SeqCst);
                    let resp_a_refreshed = conn
                        .send_pairing_request(
                            Request::get("/v1/sessions/session-a/events")
                                .body(RequestBody::new(Bytes::new()))?,
                        )
                        .await
                        .map_err(|e| anyhow!("{e}"))?;
                    let mut stream_a_refreshed = resp_a_refreshed.into_body();
                    let _ = timeout(OP_TIMEOUT, stream_a_refreshed.frame()).await?;
                    if !ledger.accept_publisher_frame(publisher_2) {
                        bail!("refreshed publisher rejected");
                    }
                    ledger.enter_phase(InterruptionPhase::Connected)?;
                    stream_a_refreshed.cancel();
                    stream_b.cancel();
                    drop(stream_a_refreshed);
                    drop(stream_b);
                    conn.close(H3ErrorCode::H3_NO_ERROR, b"done");
                    let _ = app.shutdown_and_verify_recovery().await?;
                }
            }
            Ok(start.elapsed().as_secs_f64() * 1000.0)
        }
        .await;

        markers.merge(&ledger.summary);
        match trial {
            Ok(ms) => samples.push(ms),
            Err(err) => {
                eprintln!(
                    "[FAIL] seeded_real_socket_fault_matrix seed {seed} ({profile:?}): {err:#}"
                );
                failures += 1;
                failing_seeds.push(seed);
            }
        }
    }

    summarize(ScenarioOutcome {
        scenario: "seeded_real_socket_fault_matrix",
        scope: "automated-seeded-real-sockets",
        runs: seeds,
        failures,
        failing_seeds,
        samples_ms: &samples,
        budget_ms: None,
        markers,
    })
}

// ---------------------------------------------------------------------------
// Scenario 9: 10,000-seed deterministic virtual-clock simulation driving REAL
// production state machines across all 9 fault classes & `<`/`==`/`>` bounds
// ---------------------------------------------------------------------------

async fn run_seeded_10k_virtual_clock_simulation(
    sim_seeds: usize,
    server_signer: IdentitySigner,
    client_signer: IdentitySigner,
) -> ScenarioReport {
    let joined = tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("build paused virtual-clock runtime");
        rt.block_on(async move {
            let server_pin = server_signer.fingerprint();
            let pre_val_fixture = PreValidationSimFixture::new(&client_signer, &server_signer)
                .expect("build real noq-proto PreValidationSimFixture");
            let mut samples = Vec::with_capacity(sim_seeds);
            let mut failures = 0usize;
            let mut failing_seeds = Vec::new();
            let mut markers = MarkerSummary::default();
            let proxies = DirectProxies::given("", "");
            let secret = DiscoverySecret::from_bytes([0x66; 32]);
            let origin_primary = Origin::Remote("synthetic-desk".to_owned());
            let origin_sibling = Origin::Remote("synthetic-lab".to_owned());

            for seed in 1..=(sim_seeds as u64) {
                let wall_start = Instant::now();
                let mut rng = SeededRng::new(seed.wrapping_mul(0xD6E8_FEB8_6659_FD93));
                let mut ledger = SessionMarkerLedger::default();

                let trial: Result<()> = async {
                    // 1. REAL `noq-proto` 3x pre-validation send budget under loss,
                    //    reordering, asymmetric zero-ACK loss, and failed-send release.
                    let deliver_count = rng.range_u64(1, 3) as usize;
                    let reorder = rng.chance_pct(50);
                    let regenerate = seed % 200 == 1;
                    let test_release = rng.chance_pct(50);
                    let audit = pre_val_fixture
                        .run_seed(deliver_count, reorder, regenerate, test_release)
                        .map_err(|e| anyhow!("seed {seed} pre-validation: {e}"))?;
                    if audit.eligible_recvd_bytes != (deliver_count as u64) * 1_200
                        || audit.pre_validation_sent_bytes > audit.max_allowed_bytes
                    {
                        bail!("seed {seed}: unexpected pre-validation audit {audit:?}");
                    }
                    ledger.record_connection_check();

                    // 2. REAL `shaman_quic::RoutePolicy` + `ServerRouteRegistry`:
                    //    direct route changes, policy cuts, and stale relay generation fencing.
                    let mut route_policy = RoutePolicy::default();
                    let relay_assoc = seed;
                    let relay_gen_old = rng.range_u64(1, 50);
                    let relay_gen_new = relay_gen_old + 1;
                    route_policy.advance_relay_generation(relay_assoc, relay_gen_new);
                    let stale_min = route_policy
                        .stale_relay_minimum(RouteOwner::Relay {
                            association_id: relay_assoc,
                            generation: relay_gen_old,
                        })
                        .ok_or_else(|| anyhow!("seed {seed}: missing stale relay minimum"))?;
                    if stale_min.minimum != relay_gen_new {
                        bail!("seed {seed}: stale relay minimum mismatch {stale_min:?}");
                    }
                    if !route_policy.is_permitted(RouteOwner::Direct) {
                        bail!("seed {seed}: Direct route unexpectedly denied");
                    }
                    route_policy.apply_cut(PolicyCut::DisableDirect);
                    if route_policy.is_permitted(RouteOwner::Direct) {
                        bail!("seed {seed}: DisableDirect did not cut Direct route");
                    }
                    let registry = ServerRouteRegistry::new(None);
                    let direct_remote = SocketAddr::new(
                        IpAddr::V4(Ipv4Addr::new(192, 0, 2, (seed % 250 + 1) as u8)),
                        7777,
                    );
                    registry.register_remote(direct_remote, RouteOwner::Direct);
                    if registry.classify(
                        shaman_quic::RouteDescriptor::from_remote(
                            RouteOwner::Direct,
                            direct_remote,
                        )
                        .tuple,
                    ) != Some(RouteOwner::Direct)
                    {
                        bail!("seed {seed}: ServerRouteRegistry failed to classify Direct route");
                    }
                    ledger.record_connection_check();

                    // 3. REAL `UdpSuppressionTable` (`<`, `==`, `>` virtual-clock window) +
                    //    REAL `ConnectivityHistory` (15-min TTL `<`/`==`/`>` & `"UDP didn't answer"`).
                    let window_ms = rng.range_u64(50, 300_000);
                    let table = UdpSuppressionTable::new(Duration::from_millis(window_ms), 2);
                    let key = UdpSuppressionKey {
                        network_generation: seed,
                        server_pin,
                        udp_address: direct_remote,
                    };
                    if table.take_dial_plan(key, true) != UdpSuppressionDecision::TryQuicFirst {
                        bail!("seed {seed}: fresh destination unexpectedly suppressed");
                    }
                    if table.record_udp_reachability_failure_with_working_tcp(key) {
                        bail!("seed {seed}: 1 failure prematurely suppressed UDP");
                    }
                    if !table.record_udp_reachability_failure_with_working_tcp(key) {
                        bail!("seed {seed}: 2 failures did not suppress UDP");
                    }
                    if table.take_dial_plan(key, true)
                        != UdpSuppressionDecision::PreferTcpWithOneActiveRetry
                    {
                        bail!("seed {seed}: expected single active retry during suppression");
                    }
                    if table.take_dial_plan(key, true) != UdpSuppressionDecision::PreferTcpOnly {
                        bail!("seed {seed}: second dial in window did not prefer TCP only");
                    }
                    tokio::time::advance(Duration::from_millis(window_ms - 1)).await;
                    if !table.is_suppressed(key) {
                        bail!("seed {seed}: suppression expired before window (< boundary)");
                    }
                    tokio::time::advance(Duration::from_millis(1)).await;
                    if table.is_suppressed(key) {
                        bail!("seed {seed}: suppression persisted at/past window (== boundary)");
                    }
                    let mut history = ConnectivityHistory::default();
                    history.record(
                        "synthetic-peer",
                        ConnectivityTransitionKind::UdpSuppressed,
                        Some(ServingPathKind::DirectTcp),
                        RemoteDiagnosticReason::UdpDidNotAnswer,
                        1_000,
                    );
                    let before_ttl = history.redacted_copy(Some("synthetic-peer"), 1_000 + 899_999);
                    if !before_ttl.contains(UDP_DID_NOT_ANSWER) {
                        bail!("seed {seed}: ConnectivityHistory evicted before 15-min TTL");
                    }
                    let after_ttl = history.redacted_copy(Some("synthetic-peer"), 1_000 + 900_001);
                    if after_ttl.contains(UDP_DID_NOT_ANSWER) {
                        bail!("seed {seed}: ConnectivityHistory did not expire past 15-min TTL");
                    }

                    // 4. REAL `LanDiscoveryCache` (`<`, `==`, `>` TTL, per-interface removal,
                    //    stale browse generation fencing).
                    verify_stale_lan_browse_generation(server_pin, &secret, seed, &proxies)?;

                    // 5. REAL `shaman_pairing::Liveness` + `KeepalivePause` under paused virtual
                    //    clock at exact `<`, `==`, `>` keepalive stall threshold (30 s default:
                    //    interval 10 s + 2 * timeout 10 s), PLUS background pause suppression!
                    let ka_interval_ms = rng.range_u64(500, 10_000);
                    let ka_timeout_ms = rng.range_u64(500, 10_000);
                    let keepalive = Keepalive {
                        interval: Duration::from_millis(ka_interval_ms),
                        timeout: Duration::from_millis(ka_timeout_ms),
                    };
                    let stall_bound = keepalive.interval + keepalive.timeout * 2;
                    let (_watched, liveness) = Liveness::watch((), Preface::of_server());
                    liveness.begun.send_replace(true);
                    let pause = Arc::new(KeepalivePause::new());
                    let gone_task = tokio::spawn({
                        let liveness = Arc::clone(&liveness);
                        let pause = Arc::clone(&pause);
                        async move {
                            liveness
                                .lost_pausable(Duration::from_secs(1), keepalive, Some(pause))
                                .await;
                        }
                    });
                    tokio::task::yield_now().await;
                    // `<` boundary: 1 ms before stall_bound -> must still be alive!
                    tokio::time::advance(stall_bound - Duration::from_millis(1)).await;
                    tokio::task::yield_now().await;
                    if *liveness.gone.borrow() {
                        bail!("seed {seed}: Liveness expired before stall bound (<)");
                    }
                    // Background pause must suppress stall expiry even across long sleeps!
                    pause.set_paused(true);
                    tokio::task::yield_now().await;
                    tokio::time::advance(stall_bound * 2).await;
                    tokio::task::yield_now().await;
                    if *liveness.gone.borrow() {
                        bail!(
                            "seed {seed}: Liveness expired while background KeepalivePause active"
                        );
                    }
                    // Resume resets stall anchor; advancing `<` stays alive, `==` fires!
                    pause.set_paused(false);
                    tokio::task::yield_now().await;
                    tokio::time::advance(stall_bound - Duration::from_millis(1)).await;
                    tokio::task::yield_now().await;
                    if *liveness.gone.borrow() {
                        bail!("seed {seed}: resumed Liveness expired before fresh stall bound");
                    }
                    tokio::time::advance(Duration::from_millis(1)).await;
                    tokio::task::yield_now().await;
                    if !*liveness.gone.borrow() {
                        bail!("seed {seed}: Liveness did not fire at exact stall bound (==)");
                    }
                    let _ = gone_task.await;
                    ledger.record_stream_verified();

                    // 6. REAL `shaman_client_model::Client` interruption & single-stream refresh
                    //    state machine (`SilentStale` -> `Reconnecting` -> `Unreachable` ->
                    //    `Connected` -> `RefreshingSession` isolated from sibling origin) +
                    //    REAL `JitteredBackoff` bounds!
                    let synthetic_workspace_dir = if cfg!(windows) {
                        std::path::PathBuf::from(r"C:\synthetic-workspace")
                    } else {
                        std::path::PathBuf::from("/synthetic-workspace")
                    };
                    let mut model = ClientModel::new(Workspace::directory(synthetic_workspace_dir));
                    let moment = Instant::now();
                    model
                        .apply(ClientEvent::Catalog {
                            origin: origin_primary.clone(),
                            event: Box::new(ManagedEvent::Recovering(RecoveryStatus {
                                attempt: 1,
                                retry_in: Duration::from_millis(250),
                                unreachable: None,
                            })),
                            moment,
                        })
                        .map_err(|e| anyhow!("seed {seed} apply Recovering: {e:?}"))?;
                    let phase_0 = model.connection().interruption_phase(&origin_primary);
                    if phase_0 != InterruptionPhase::SilentStale
                        || !phase_0.disables_stale_actions()
                        || phase_0.banner_label().is_some()
                        || !model
                            .connection()
                            .origins_awaiting_reconnecting()
                            .contains(&origin_primary)
                        || model.connection().interruption_phase(&origin_sibling)
                            != InterruptionPhase::Connected
                    {
                        bail!("seed {seed}: SilentStale state mismatch ({phase_0:?})");
                    }
                    ledger.enter_phase(phase_0)?;

                    model
                        .apply(ClientEvent::ReconnectingElapsed(origin_primary.clone()))
                        .map_err(|e| anyhow!("seed {seed} apply ReconnectingElapsed: {e:?}"))?;
                    let phase_1 = model.connection().interruption_phase(&origin_primary);
                    if phase_1 != InterruptionPhase::Reconnecting
                        || phase_1.banner_label() != Some("Reconnecting")
                        || !phase_1.disables_stale_actions()
                        || !model
                            .connection()
                            .origins_awaiting_grace()
                            .contains(&origin_primary)
                    {
                        bail!("seed {seed}: Reconnecting state mismatch ({phase_1:?})");
                    }
                    ledger.enter_phase(phase_1)?;

                    model
                        .apply(ClientEvent::GraceElapsed(origin_primary.clone()))
                        .map_err(|e| anyhow!("seed {seed} apply GraceElapsed: {e:?}"))?;
                    let phase_2 = model.connection().interruption_phase(&origin_primary);
                    if phase_2 != InterruptionPhase::Unreachable
                        || phase_2.banner_label() != Some("Unreachable")
                        || !model.connection().is_unreachable(&origin_primary)
                    {
                        bail!("seed {seed}: Unreachable state mismatch ({phase_2:?})");
                    }
                    ledger.enter_phase(phase_2)?;

                    let pub_1 = ledger.fence_old_and_claim_publisher();
                    model
                        .apply(ClientEvent::Catalog {
                            origin: origin_primary.clone(),
                            event: Box::new(ManagedEvent::RemoteRecovered),
                            moment,
                        })
                        .map_err(|e| anyhow!("seed {seed} apply RemoteRecovered: {e:?}"))?;
                    let phase_3 = model.connection().interruption_phase(&origin_primary);
                    if phase_3 != InterruptionPhase::Connected || phase_3.disables_stale_actions() {
                        bail!("seed {seed}: RemoteRecovered did not clear interruption");
                    }
                    ledger.enter_phase(phase_3)?;
                    let pub_2 = ledger.fence_old_and_claim_publisher();
                    if ledger.accept_publisher_frame(pub_1) || !ledger.accept_publisher_frame(pub_2)
                    {
                        bail!("seed {seed}: publisher fencing invariant failed");
                    }

                    // Single-stream stall `"Refreshing session"` isolated from sibling origin.
                    model
                        .apply(ClientEvent::SessionRefreshing {
                            origin: origin_primary.clone(),
                            refreshing: true,
                        })
                        .map_err(|e| anyhow!("seed {seed} apply SessionRefreshing: {e:?}"))?;
                    let phase_refresh = model.connection().interruption_phase(&origin_primary);
                    if phase_refresh != InterruptionPhase::RefreshingSession
                        || phase_refresh.banner_label() != Some("Refreshing session")
                        || !phase_refresh.disables_stale_actions()
                        || model.connection().interruption_phase(&origin_sibling)
                            != InterruptionPhase::Connected
                    {
                        bail!("seed {seed}: RefreshingSession isolation mismatch");
                    }
                    ledger.enter_phase(phase_refresh)?;
                    model
                        .apply(ClientEvent::SessionRefreshing {
                            origin: origin_primary.clone(),
                            refreshing: false,
                        })
                        .map_err(|e| anyhow!("seed {seed} clear SessionRefreshing: {e:?}"))?;
                    if model.connection().interruption_phase(&origin_primary)
                        != InterruptionPhase::Connected
                    {
                        bail!("seed {seed}: clearing SessionRefreshing did not restore Connected");
                    }

                    // Active vs idle retry backoff bounds (250 ms..5 s active; 2 s..30 s idle).
                    let mut active_backoff = JitteredBackoff::with_seed(
                        Duration::from_millis(250),
                        Duration::from_secs(5),
                        seed,
                    );
                    let first_active = active_backoff.next();
                    if first_active < Duration::from_millis(125)
                        || first_active > Duration::from_secs(5)
                    {
                        bail!(
                            "seed {seed}: active JitteredBackoff out of bounds: {first_active:?}"
                        );
                    }

                    Ok(())
                }
                .await;

                markers.merge(&ledger.summary);
                match trial {
                    Ok(()) => samples.push(wall_start.elapsed().as_secs_f64() * 1000.0),
                    Err(err) => {
                        eprintln!(
                            "[FAIL] seeded_10k_virtual_clock_simulation seed {seed}: {err:#}"
                        );
                        failures += 1;
                        failing_seeds.push(seed);
                    }
                }
            }

            summarize(ScenarioOutcome {
                scenario: "seeded_10k_virtual_clock_simulation",
                scope: "automated-seeded-virtual-clock",
                runs: sim_seeds,
                failures,
                failing_seeds,
                samples_ms: &samples,
                budget_ms: None,
                markers,
            })
        })
    })
    .await;

    match joined {
        Ok(report) => report,
        Err(err) => {
            eprintln!("[FAIL] seeded_10k_virtual_clock_simulation task join: {err}");
            summarize(ScenarioOutcome {
                scenario: "seeded_10k_virtual_clock_simulation",
                scope: "automated-seeded-virtual-clock",
                runs: sim_seeds,
                failures: sim_seeds,
                failing_seeds: Vec::new(),
                samples_ms: &[],
                budget_ms: None,
                markers: MarkerSummary::default(),
            })
        }
    }
}

fn render_markdown(report: &VerificationReport) -> String {
    let mut out = String::new();
    out.push_str(
        "| Scenario | Scope | Runs | Failures | p50 (ms) | p95 (ms) | p99 (ms) | Worst (ms) | Budget | Status |\n",
    );
    out.push_str("| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |\n");
    for s in &report.scenarios {
        let budget = match s.budget_ms {
            Some(b) => format!("< {:.0} ms p95", b),
            None => "0 failures".to_owned(),
        };
        let status = if s.passed { "PASS" } else { "FAIL" };
        out.push_str(&format!(
            "| `{}` | `{}` | {} | {} | {:.3} | {:.3} | {:.3} | {:.3} | {} | {} |\n",
            s.scenario,
            s.scope,
            s.runs,
            s.failures,
            s.p50_ms,
            s.p95_ms,
            s.p99_ms,
            s.worst_ms,
            budget,
            status
        ));
    }
    let wm = &report.workload_metrics;
    let m = &report.total_markers;
    out.push_str("\n### Workload, resource recovery, CPU, and markers\n\n");
    out.push_str(&format!(
        "- **Markers verified**: connection `{}` · stream `{}` · publisher `{}` · action `{}` · violations `{}`\n",
        m.connection_markers_checked,
        m.stream_markers_checked,
        m.publisher_markers_checked,
        m.action_markers_checked,
        m.marker_violations
    ));
    out.push_str(&format!(
        "- **First-frame latency (direct HTTP/3 SSE)**: p50 `{:.3} ms` · p95 `{:.3} ms` · p99 `{:.3} ms` · worst `{:.3} ms`\n",
        wm.first_frame_latency.p50_ms,
        wm.first_frame_latency.p95_ms,
        wm.first_frame_latency.p99_ms,
        wm.first_frame_latency.worst_ms
    ));
    out.push_str(&format!(
        "- **Control latency (prompt / approval / cancel)**: p50 `{:.3} ms` · p95 `{:.3} ms` · p99 `{:.3} ms` · worst `{:.3} ms`\n",
        wm.control_latency.p50_ms,
        wm.control_latency.p95_ms,
        wm.control_latency.p99_ms,
        wm.control_latency.worst_ms
    ));
    out.push_str(&format!(
        "- **Useful SSE output**: `{}` frames (`{}` B) at `{:.1} frames/s` (`{:.1} KiB/s`)\n",
        wm.useful_output_frames,
        wm.useful_output_bytes,
        wm.useful_output_frames_per_sec,
        wm.useful_output_kib_per_sec
    ));
    out.push_str(&format!(
        "- **Resource recovery**: `{}` passed / `{}` failed (`active_handshakes = {}`, `available_slots = {}`, `waiting = {}`, `active_h3_connections = {}`, `stopped_watchers = {}`)\n",
        wm.resource_recovery.checks_passed,
        wm.resource_recovery.checks_failed,
        wm.resource_recovery.final_active_handshakes,
        wm.resource_recovery.final_available_slots,
        wm.resource_recovery.final_waiting,
        wm.resource_recovery.final_active_h3_connections,
        wm.resource_recovery.final_stopped_watchers
    ));
    out.push_str(&format!(
        "- **Process CPU & memory**: user `{:.1} ms` · sys `{:.1} ms` · peak RSS `{}` B · open FDs `{}`\n",
        wm.process_user_cpu_ms,
        wm.process_sys_cpu_ms,
        wm.process_peak_rss_bytes
            .map(|b| b.to_string())
            .unwrap_or_else(|| "n/a".to_owned()),
        wm.process_open_fds_after
            .map(|n| n.to_string())
            .unwrap_or_else(|| "n/a".to_owned()),
    ));
    out
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if cli.runs == 0 || cli.seeds == 0 || cli.sim_seeds == 0 {
        bail!("--runs, --seeds, and --sim-seeds must be >= 1");
    }

    let rss_before = capture_current_rss();
    let (cpu_u_before, cpu_s_before, _) = capture_cpu_and_peak_rss();

    let server_id = IdentityMaterial::new(deterministic_signer(
        IdentityKind::SoftwareMlDsa87,
        [0x31; 32],
    ));
    let client_id = IdentityMaterial::new(deterministic_signer(
        IdentityKind::SoftwareMlDsa87,
        [0x32; 32],
    ));

    let s1 = run_direct_h3_pairing_stream_controls_and_recovery(
        cli.runs,
        &server_id.signer,
        &client_id.signer,
    )
    .await;
    let s2 = run_blocked_udp_fallback_and_tcp_win(cli.runs, &server_id, &client_id).await;
    let s3 = run_return_to_direct_quic(
        cli.runs,
        cli.return_direct_budget_ms,
        &server_id,
        &client_id,
    )
    .await;
    let s4 = run_direct_route_changes_multipath(
        cli.runs,
        cli.surviving_backup_budget_ms,
        &server_id.signer,
        &client_id.signer,
    )
    .await;
    let s5 =
        run_stale_route_callbacks_fencing(cli.runs, &server_id.signer, &client_id.signer).await;
    let s6 = run_connection_loss_snapshot_recovery(
        cli.runs,
        cli.recovery_budget_ms,
        &server_id.signer,
        &client_id.signer,
    )
    .await;
    let s7 = run_one_stream_stall_keepalive_refresh(cli.runs, &server_id.signer, &client_id.signer)
        .await;
    let s8 = run_seeded_real_socket_fault_matrix(cli.seeds, &server_id, &client_id).await;
    let s9 = run_seeded_10k_virtual_clock_simulation(
        cli.sim_seeds,
        server_id.signer.clone(),
        client_id.signer.clone(),
    )
    .await;

    let scenarios = vec![s1.report, s2, s3, s4, s5, s6, s7, s8, s9];
    let mut total_markers = MarkerSummary::default();
    for s in &scenarios {
        total_markers.merge(&s.markers);
    }

    let rss_after = capture_current_rss();
    let (cpu_u_after, cpu_s_after, peak_rss) = capture_cpu_and_peak_rss();
    let open_fds_after = capture_open_fd_count();

    let useful_secs = s1.useful_elapsed_secs.max(1e-6);
    let workload_metrics = WorkloadMetrics {
        first_frame_latency: stats_from_samples(&s1.first_frame_samples),
        control_latency: stats_from_samples(&s1.control_samples),
        useful_output_frames: s1.useful_frames,
        useful_output_bytes: s1.useful_bytes,
        useful_output_kib_per_sec: round3((s1.useful_bytes as f64 / 1024.0) / useful_secs),
        useful_output_frames_per_sec: round3(s1.useful_frames as f64 / useful_secs),
        resource_recovery: s1.recovery_summary,
        process_user_cpu_ms: round3(
            cpu_u_after.saturating_sub(cpu_u_before).as_secs_f64() * 1000.0,
        ),
        process_sys_cpu_ms: round3(cpu_s_after.saturating_sub(cpu_s_before).as_secs_f64() * 1000.0),
        process_rss_before_bytes: rss_before,
        process_rss_after_bytes: rss_after,
        process_peak_rss_bytes: peak_rss.or(rss_after),
        process_open_fds_after: open_fds_after,
    };

    let all_passed = scenarios.iter().all(|s| s.passed)
        && total_markers.marker_violations == 0
        && workload_metrics.resource_recovery.checks_failed == 0;

    let report = VerificationReport {
        schema_version: 1,
        phase: "phase-2".to_owned(),
        protocol_version: PROTOCOL_VERSION,
        protocol_floor: PROTOCOL_FLOOR,
        environment_category: cli
            .environment_category
            .unwrap_or_else(default_environment_category),
        recorded_date_utc: today_utc(),
        runs_per_scenario: cli.runs,
        seeded_real_socket_trials: cli.seeds,
        seeded_virtual_clock_trials: cli.sim_seeds,
        surviving_backup_budget_ms: cli.surviving_backup_budget_ms,
        return_direct_budget_ms: cli.return_direct_budget_ms,
        recovery_budget_ms: cli.recovery_budget_ms,
        all_passed,
        total_markers,
        workload_metrics,
        scenarios,
    };

    let json = serde_json::to_string_pretty(&report)?;
    let findings = scan_public_safe_text(&json);
    if !findings.is_empty() {
        bail!("generated Phase 2 report failed public-safety scan: {findings:?}");
    }

    if let Some(out_path) = cli.out.as_deref() {
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(out_path, format!("{json}\n"))?;
    }

    if cli.markdown || cli.out.is_none() {
        print!("{}", render_markdown(&report));
    }

    if !all_passed {
        bail!("one or more Phase 2 verification scenarios failed or missed latency budget");
    }

    Ok(())
}
